use super::{
    Binding, Command, Commands, Notice, PluginStatus, RuntimeState, SourceError,
    jobs::{Work, guarded},
    worker::{FaultState, PendingSend, PendingUninstall, Plugin, Window, Worker},
};
use crate::actor::{Status, Update};
use crate::diagnostics::DiagnosticSource;
use crate::instance::Blob;
use crate::ledger::Resource;
use crate::requests::RequestTicket;
use crate::subtitle_transfer::{
    ExecutedSubtitleTransfer, ScopedTransferRequest, SubtitleBindingContext,
    execute_scoped_transfer_http,
};
use iris_api::v2::{Capability, ErrorCode, Generation, HostCommand, HostEvent, Id, Role};
use std::{collections::BTreeSet, sync::Arc};

struct WindowSend {
    window: Id,
    event: HostEvent<serde_json::Value>,
    generation: Generation,
    request: Option<Arc<RequestTicket>>,
    user_initiated: bool,
    wake_if_dormant: bool,
    attachment: Option<(Id, Arc<Blob>)>,
}

pub(super) struct AttachedSend<'a> {
    pub window: Id,
    pub event: HostEvent<serde_json::Value>,
    pub generation: Generation,
    pub request: Option<&'a Arc<RequestTicket>>,
    pub user_initiated: bool,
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
            Command::Snapshot { window, snapshot } => {
                if let Some(window) = self.active_window_mut(window) {
                    window.snapshot = Some(snapshot);
                }
            }
            Command::SyncChapters {
                window,
                duration,
                chapters,
            } => {
                if let Some(window) = self.active_window_mut(window) {
                    let snap = window
                        .snapshot
                        .get_or_insert_with(iris_api::v2::source::PlaybackSnapshot::default);
                    snap.duration = duration;
                    if !chapters.is_empty() {
                        snap.chapters = chapters;
                    }
                }
            }
            Command::Open { inbox, snapshot } => {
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
                        snapshot,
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
                            running.standby.mark_missed_snapshot();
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
                    for access in refreshed_access {
                        inbox_state.access.insert(access.owner.clone(), access);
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
                window,
                plugin,
                event,
                generation,
                request,
                user_initiated,
                wake_if_dormant,
                attachment,
            } => {
                let request_id = request.as_ref().map(|r| r.id);
                let result = self.send(
                    &plugin,
                    WindowSend {
                        window,
                        event,
                        generation,
                        request,
                        user_initiated,
                        wake_if_dormant,
                        attachment,
                    },
                );
                if let Err((error, req_back)) = result {
                    let was_cancelled = req_back.as_ref().is_some_and(|r| r.cancel.is_cancelled());
                    if let Some(request) = req_back {
                        request.cancel.cancel();
                        if let Some(window) = self.active_window(window) {
                            let _ = window.inbox.lock().requests.fail(
                                &request.owner,
                                request.id,
                                request.generation,
                            );
                        }
                    }
                    // Stale/cancelled non-request events (e.g. a Tick or StateChanged
                    // racing with Advance) are expected and should not toast errors.
                    if !(matches!(error, ErrorCode::StaleHandle | ErrorCode::Cancelled)
                        && (request_id.is_none() || was_cancelled))
                    {
                        self.error(window, Some(plugin), request_id, error, None);
                    }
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
                let telemetry = self.config.runtime.resources.telemetry.clone();
                let Some(state) = self.plugins.get_mut(&plugin) else {
                    self.error(window, Some(plugin), None, ErrorCode::StaleHandle, None);
                    return;
                };
                if !state.enabled || self.uninstalling.contains_key(&plugin) {
                    self.error(window, Some(plugin), None, ErrorCode::StaleHandle, None);
                    return;
                }
                if state.fault.is_suspended() {
                    self.error(window, Some(plugin), None, ErrorCode::Denied, None);
                    return;
                }
                if state.fault.is_runtime_auto_paused() {
                    self.error(window, Some(plugin), None, ErrorCode::BadState, None);
                    return;
                }
                if state.record.is_ok() {
                    state.fault.clear_if_retryable();
                }
                if let Some(err) = state.fault.failure_code() {
                    self.error(window, Some(plugin), None, err, None);
                    return;
                }
                state.windows.want.insert(window);
                if hold_ui {
                    state.windows.ui.insert(window);
                }
                let (was_standby, missed_snapshot) = state.clear_standby(&telemetry);
                if was_standby
                    && missed_snapshot
                    && state.windows.attached.contains(&window)
                    && let Some(control) = state.control()
                    && control.status() == Status::Ready
                    && let Some(win) = self.windows.get(&window)
                    && let Some(snap) = win.snapshot.clone()
                    && (control.installed().grants.contains(&Capability::ReadState)
                        || control
                            .installed()
                            .grants
                            .contains(&Capability::ReadChapters))
                {
                    let _ = control.send(
                        window,
                        HostEvent::StateChanged {
                            generation: win.generation,
                            snapshot: snap,
                        },
                    );
                }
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
                    if !state.enabled || self.uninstalling.contains_key(&plugin) {
                        self.error(window, Some(plugin), None, ErrorCode::StaleHandle, None);
                        return;
                    }
                    (
                        state.record.as_ref().ok().cloned(),
                        state.manifest.as_ref().map(|m| m.version.clone()),
                        state.fault.is_suspended(),
                    )
                };
                if let (Some(rec), ver, true) = precheck
                    && let Err(err) = self.fault_store.prepare_manual_retry(
                        &rec.installation_id,
                        ver.as_deref(),
                        rec.digest,
                    )
                {
                    log::warn!(
                        "fault store manual retry failed for `{plugin}` ({err:?}); staying suspended Fail-Closed"
                    );
                    self.error(window, Some(plugin), None, err, None);
                    return;
                }
                if let Some(state) = self.plugins.get_mut(&plugin) {
                    state.stop_and_retire(&telemetry, &mut self.retiring);
                    state.fault = FaultState::Clear;
                    state.windows.want.insert(window);
                    state.windows.ui.insert(window);
                    state.status = PluginStatus::Dormant;
                    state.runtime_state = RuntimeState::Dormant;
                }
                self.dirty = true;
            }
            #[cfg(test)]
            Command::SetStandbyTtl(ttl) => {
                self.standby_ttl = ttl;
            }
            Command::Enabled { plugin, enabled } => {
                let telemetry = self.config.runtime.resources.telemetry.clone();
                let mut disabled_target = None;
                let mut enabled_asset = None;
                if let Some(state) = self.plugins.get_mut(&plugin) {
                    state.enabled = enabled;
                    if enabled {
                        state.fault.clear_non_suspended();
                        state.restart = state.is_declarative();
                        if state.manifest.is_some()
                            && let Ok(rec) = &state.record
                        {
                            enabled_asset = Some((rec.installation_id.clone(), rec.digest));
                        }
                        self.config.disabled.remove(&plugin);
                    } else {
                        disabled_target = state
                            .record
                            .as_ref()
                            .ok()
                            .map(|r| (plugin.clone(), r.installation_id.clone()));
                        state.restart = false;
                        state.stop_with_telemetry(&telemetry);
                        self.config.disabled.insert(plugin);
                    }
                    self.dirty = true;
                }
                if let Some((inst_id, digest)) = enabled_asset {
                    self.shared.assets.allow_version(&inst_id, digest);
                }
                if let Some((plugin_id, inst_id)) = disabled_target {
                    self.shared.subtitle_transfers.revoke_installation(&inst_id);
                    self.fail_plugin_requests(&plugin_id, &inst_id, ErrorCode::Cancelled);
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
                if self.uninstalling.contains_key(&plugin) {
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
                state.status = PluginStatus::Stopping;
                state.runtime_state = RuntimeState::Disabled;
                self.shared
                    .assets
                    .invalidate_installation(&record.installation_id);
                self.shared
                    .subtitle_transfers
                    .revoke_installation(&record.installation_id);
                for win in self.windows.values() {
                    win.inbox
                        .lock()
                        .requests
                        .cancel_owner(&record.installation_id);
                }
                self.uninstalling.insert(
                    plugin,
                    PendingUninstall {
                        window,
                        keep_data,
                        record: Some(record),
                    },
                );
                self.dirty = true;
            }
            Command::Reload { disabled } => {
                if let Some(disabled) = disabled {
                    self.config.disabled = disabled;
                }
                let telemetry = self.config.runtime.resources.telemetry.clone();
                let mut stopped_targets = Vec::new();
                for (id, plugin) in &mut self.plugins {
                    let enabled = !self.config.disabled.contains(id);
                    plugin.enabled = enabled;
                    plugin.stop_with_telemetry(&telemetry);
                    plugin.restart = enabled && plugin.is_declarative();
                    if !enabled {
                        plugin.fault.clear_non_suspended();
                    } else if let FaultState::Failed { code, .. } = plugin.fault {
                        plugin.fault = FaultState::Failed {
                            code,
                            kind: super::worker::FailureKind::Hard,
                        };
                    }
                    if let Ok(rec) = &plugin.record {
                        stopped_targets.push((id.clone(), rec.installation_id.clone()));
                    }
                }
                for (id, inst_id) in stopped_targets {
                    self.shared.subtitle_transfers.revoke_installation(&inst_id);
                    self.fail_plugin_requests(&id, &inst_id, ErrorCode::Cancelled);
                }
                self.rescan = true;
                self.dirty = true;
            }
            Command::SyncDisabled { disabled } => {
                self.config.disabled = disabled;
                let telemetry = self.config.runtime.resources.telemetry.clone();
                let mut disabled_targets = Vec::new();
                let mut enabled_assets = Vec::new();
                for (id, plugin) in &mut self.plugins {
                    let enabled = !self.config.disabled.contains(id);
                    if plugin.enabled != enabled {
                        plugin.enabled = enabled;
                        if enabled {
                            plugin.fault.clear_non_suspended();
                            plugin.restart = plugin.is_declarative();
                            if plugin.manifest.is_some()
                                && let Ok(rec) = &plugin.record
                            {
                                enabled_assets.push((rec.installation_id.clone(), rec.digest));
                            }
                        } else {
                            plugin.restart = false;
                            plugin.stop_with_telemetry(&telemetry);
                            if let Ok(rec) = &plugin.record {
                                disabled_targets.push((id.clone(), rec.installation_id.clone()));
                            }
                        }
                        self.dirty = true;
                    }
                }
                for (inst_id, digest) in enabled_assets {
                    self.shared.assets.allow_version(&inst_id, digest);
                }
                for (id, inst_id) in disabled_targets {
                    self.shared.subtitle_transfers.revoke_installation(&inst_id);
                    self.fail_plugin_requests(&id, &inst_id, ErrorCode::Cancelled);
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
                if self.reviews.get(&id).is_some_and(|r| r.window == window)
                    && let Some(review) = self.reviews.remove(&id)
                {
                    if review.review.is_some() {
                        self.review_slots.remove(&id);
                    }
                    self.dev_review_sources.remove(&id);
                    review.cancel.cancel();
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

    fn send(
        &mut self,
        plugin: &str,
        send: WindowSend,
    ) -> Result<(), (ErrorCode, Option<Arc<RequestTicket>>)> {
        let WindowSend {
            window,
            event,
            generation,
            request,
            user_initiated,
            wake_if_dormant,
            attachment,
        } = send;
        let context_scoped_event = is_context_scoped_event(&event);
        let seek_tolerant_event = is_media_seek_tolerant_event(&event);
        let state = match self.active_window_mut(window) {
            Some(w) => w,
            None => return Err((ErrorCode::StaleHandle, request)),
        };
        let (closed, inbox_gen, media_trigger) = {
            let s = state.inbox.lock();
            let trigger = match &event {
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
        let gen_ok = if context_scoped_event {
            generation.context == state.generation.context
                && generation.context == inbox_gen.context
        } else if seek_tolerant_event {
            generation.media == state.generation.media
                && generation.context == state.generation.context
                && generation.media == inbox_gen.media
                && generation.context == inbox_gen.context
        } else {
            generation == state.generation && generation == inbox_gen
        };
        if closed || !gen_ok {
            return Err((ErrorCode::StaleHandle, request));
        }
        if let HostEvent::MediaOpened { snapshot, .. } | HostEvent::StateChanged { snapshot, .. } =
            &event
        {
            state.snapshot = Some(snapshot.clone());
        }
        let current_generation = state.generation;
        let latest_snapshot = state.snapshot.clone();
        // Observe idleness BEFORE queueing passive work. If the last callback
        // finished between two ticks, sampling only after dispatch can see a
        // busy mailbox forever. Keep the same lease and pending-work checks as
        // the normal poll, and never evict in front of a foreground request.
        if !wake_if_dormant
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
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let Some(entry) = self.plugins.get_mut(plugin) else {
            return Err((ErrorCode::StaleHandle, request));
        };
        if media_trigger
            .as_ref()
            .is_some_and(|grant| !entry.record.as_ref().is_ok_and(|i| grant.matches(i)))
        {
            return Err((ErrorCode::StaleHandle, request));
        }
        if entry.fault.is_suspended() {
            return Err((ErrorCode::Denied, request));
        }
        if entry.fault.is_runtime_auto_paused() {
            return Err((ErrorCode::BadState, request));
        }
        if wake_if_dormant && entry.record.is_ok() {
            entry.fault.clear_if_retryable();
        }
        if let Some(error) = entry.fault.failure_code() {
            return Err((error, request));
        }
        if !entry.enabled {
            return Err((ErrorCode::Backpressure, request));
        }
        let is_ready_attached = entry.windows.attached.contains(&window)
            && entry.control().is_some_and(|c| c.status() == Status::Ready);
        if is_ready_attached {
            if let Some(running) = entry.running_mut()
                && running.standby.is_standby()
            {
                if !wake_if_dormant {
                    // Never deliver passive broadcasts/ticks to a Standby plugin
                    // (otherwise `pending_actor_work` resets `standby_since` every tick).
                    running.standby.mark_missed_snapshot();
                    return Ok(());
                }
                let (_, had_missed_snapshot) = running.standby.leave(&telemetry);
                if had_missed_snapshot
                    && (running
                        .control
                        .installed()
                        .grants
                        .contains(&Capability::ReadState)
                        || running
                            .control
                            .installed()
                            .grants
                            .contains(&Capability::ReadChapters))
                {
                    let snap = latest_snapshot.unwrap_or_default();
                    let _ = running.control.send(
                        window,
                        HostEvent::StateChanged {
                            generation: current_generation,
                            snapshot: snap,
                        },
                    );
                }
            }
            return self
                .send_attached(
                    plugin,
                    AttachedSend {
                        window,
                        event,
                        generation,
                        request: request.as_ref(),
                        user_initiated,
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
        entry.clear_standby(&telemetry);
        entry.windows.pending_sends.push_back(PendingSend {
            media_trigger,
            window,
            event,
            generation,
            request,
            user_initiated,
            attachment,
        });
        self.dirty = true;
        Ok(())
    }

    pub(super) fn send_attached(
        &mut self,
        plugin: &str,
        send: AttachedSend<'_>,
    ) -> Result<(), ErrorCode> {
        let AttachedSend {
            window,
            event,
            generation,
            request,
            user_initiated,
            attachment,
        } = send;
        let state = self.active_window(window).ok_or(ErrorCode::StaleHandle)?;
        let context_scoped_event = is_context_scoped_event(&event);
        let seek_tolerant_event = is_media_seek_tolerant_event(&event);
        let gen_ok = if context_scoped_event {
            generation.context == state.generation.context
        } else if seek_tolerant_event {
            generation.media == state.generation.media
                && generation.context == state.generation.context
        } else {
            generation == state.generation
        };
        if !gen_ok {
            return Err(ErrorCode::StaleHandle);
        }
        let latest_snapshot = state.snapshot.clone();
        let current_generation = state.generation;
        let plugin_entry = self.plugins.get(plugin).ok_or(ErrorCode::StaleHandle)?;
        let control = plugin_entry.control().ok_or(ErrorCode::Backpressure)?;
        if let HostEvent::WorkbenchRegionRequest { duration, .. } = &event
            && control
                .installed()
                .grants
                .contains(&Capability::ReadChapters)
        {
            let snap = latest_snapshot.unwrap_or_else(|| iris_api::v2::source::PlaybackSnapshot {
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
                Some(request.cancel.clone()),
                user_initiated,
                attachment,
            )
        } else {
            control.send_with_blob(window, event, None, user_initiated, attachment)
        }
    }

    fn approve(
        &mut self,
        window: Id,
        id: Id,
        grants: BTreeSet<Capability>,
        keep: bool,
    ) -> Result<(), ErrorCode> {
        let pending = self.reviews.get(&id).ok_or(ErrorCode::StaleHandle)?;
        if pending.window != window {
            return Err(ErrorCode::Denied);
        }
        if pending.expires.is_expired() || self.active_window(window).is_none() {
            return Err(ErrorCode::StaleHandle);
        }
        if pending
            .review
            .as_ref()
            .is_none_or(|review| self.uninstalling.contains_key(&review.manifest().id))
        {
            return Err(ErrorCode::Backpressure);
        }
        let lease = self.reserve_job_lease()?;
        let Some(review) = self.reviews.remove(&id).and_then(|p| p.review) else {
            return Err(ErrorCode::StaleHandle);
        };
        let dev_source = self.dev_review_sources.remove(&id);
        let mut installer = self.config.installer.clone();
        let setup = self.config.runtime.clone();
        let result = self.submit_reserved(false, "install", lease, move || Work::Installed {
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
            self.review_slots.remove(&id);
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
        if update.is_cancelled() {
            return;
        }
        let Some(binding) = self
            .plugins
            .get(plugin)
            .and_then(Plugin::binding)
            .filter(|b| b.is_live())
            .cloned()
        else {
            return;
        };
        if let Some(window) = update.window {
            let Some(current_gen) = self.active_window(window).map(|w| w.generation) else {
                return;
            };
            if update.generation.context != current_gen.context {
                return;
            }
            let update = Arc::new(update);
            let same_media = update.generation == current_gen;
            let mut indices = Vec::new();
            for (index, command) in update.commands.iter().enumerate() {
                let result = match command {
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
                    HostCommand::SubmitTranslatedSubtitle { .. } => {
                        if update.generation.media == current_gen.media {
                            indices.push(index);
                        }
                        Ok(())
                    }
                    HostCommand::SetWorkbenchRegion { .. } => {
                        if update.generation.media == current_gen.media {
                            indices.push(index);
                        }
                        Ok(())
                    }
                    HostCommand::RequestOrigin { request_id, origin } => self.request_origin(
                        window,
                        binding.clone(),
                        update.generation,
                        *request_id,
                        origin,
                    ),
                    HostCommand::ProvideSourcePage { request_id, page } => self.source_page(
                        window,
                        binding.clone(),
                        update.generation,
                        *request_id,
                        (**page).clone(),
                    ),
                    HostCommand::ResolveStream { request_id, media } => {
                        if !same_media {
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
                        if same_media || is_slot_command(command) {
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
                    // Late/cancelled source responses are discarded, not allowed
                    // to replace a newer view or to start unsolicited playback.
                    if !matches!(error, ErrorCode::StaleHandle | ErrorCode::Cancelled) {
                        if let HostCommand::RequestOrigin { request_id, origin } = command {
                            let notified = self
                                .plugins
                                .get(plugin)
                                .and_then(Plugin::control)
                                .is_some_and(|control| {
                                    control
                                        .send(
                                            window,
                                            HostEvent::OriginGranted {
                                                request_id: *request_id,
                                                origin: origin.clone(),
                                                grant: None,
                                                insecure_auth: false,
                                            },
                                        )
                                        .is_ok()
                                });
                            self.error(
                                window,
                                Some(plugin.into()),
                                (!notified).then_some(*request_id),
                                error,
                                None,
                            );
                        } else {
                            let request = match command {
                                HostCommand::ProvideSourcePage { request_id, .. }
                                | HostCommand::ResolveStream { request_id, .. } => {
                                    Some(*request_id)
                                }
                                _ => None,
                            };
                            self.error(window, Some(plugin.into()), request, error, None);
                        }
                    }
                }
            }
            if !indices.is_empty()
                && let Some(win) = self.active_window(window)
                && win
                    .inbox
                    .push(Notice::Commands(Commands {
                        binding,
                        update,
                        indices,
                    }))
                    .is_err()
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
            indices,
        };
        if let Some(state) = self.plugins.get_mut(plugin) {
            if state.windows.global_updates.len() >= 8 {
                state.windows.global_updates.remove(0);
            }
            state.windows.global_updates.push(commands.clone());
        }
        let attached_windows = self
            .plugins
            .get(plugin)
            .map(|state| state.windows.attached.clone())
            .unwrap_or_default();
        let mut backpressured = false;
        for win_id in attached_windows {
            if let Some(win) = self.windows.get(&win_id)
                && win.inbox.push(Notice::Commands(commands.clone())).is_err()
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
        let page = inbox.lock().requests.accept_page(
            &binding.installed.installation_id,
            request,
            generation.context,
            page,
        )?;
        inbox.push(Notice::Page {
            binding,
            generation,
            request,
            page: Arc::new(page),
        })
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
        let ticket = inbox
            .lock()
            .requests
            .take(&owner, request, update.generation.context)?;
        if !matches!(
            ticket.target,
            super::super::requests::RequestTarget::Resolve { .. }
                | super::super::requests::RequestTarget::Url { .. }
        ) {
            return Err(ErrorCode::Denied);
        }
        let control = self
            .plugins
            .get(&binding.installed.plugin_id)
            .and_then(Plugin::control)
            .ok_or(ErrorCode::StaleHandle)?;
        let permit = control.playback_permit(window, update.generation)?;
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
                if !binding.is_live()
                    || ticket.cancel.is_cancelled()
                    || inbox.generation() != update.generation
                {
                    return;
                }
                let notice = match result {
                    Ok(mut playback) => {
                        playback.notice_lease = Some(memory);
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
                            binding,
                            generation: update.generation,
                            ticket,
                            playback,
                            playlist: media.playlist,
                            timeline,
                        }
                    }
                    Err(code) => Notice::Error {
                        plugin: Some(binding.installed.plugin_id.clone()),
                        request: Some(request),
                        code,
                        message: None,
                    },
                };
                let id = binding_id(&notice);
                if inbox.push(notice) == Err(ErrorCode::Backpressure)
                    && let Some(id) = id
                {
                    inbox.lock().faults.insert(id, ErrorCode::Backpressure);
                    if let Some(shared) = shared.upgrade() {
                        shared.signal();
                    }
                }
            }),
        )
    }

    fn publish_source_summaries(
        &mut self,
        plugin: &str,
        binding: &Binding,
        source_id: &str,
        entries: &[iris_api::v2::SourceEntrySummary],
    ) -> Result<(), ErrorCode> {
        if !binding.installed.grants.contains(&Capability::MediaSource) {
            return Err(ErrorCode::Denied);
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
            let (track_id, workbench_alive) = match grant_track_wb {
                Some(g) => (
                    g.track_id,
                    g.workbench_instance_id
                        .is_none_or(|wb| sub.alive_workbenches.contains(&wb)),
                ),
                None => (sub.track_id.unwrap_or(0), true),
            };
            let track_revision = sub.track_revisions.get(&track_id).copied().unwrap_or(0);
            SubtitleBindingContext {
                session_id: sub.session_id,
                media_id: sub.media_id,
                media_generation: inbox_state.generation.media,
                track_id,
                track_revision,
                installation_id: binding.installed.installation_id.clone(),
                content_digest: binding.installed.digest,
                workbench_alive,
            }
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

fn binding_id(notice: &Notice) -> Option<String> {
    match notice {
        Notice::Playback { binding, .. } => Some(binding.installed.plugin_id.clone()),
        Notice::Error { plugin, .. } => plugin.clone(),
        _ => None,
    }
}

fn is_context_scoped_event(event: &HostEvent<serde_json::Value>) -> bool {
    matches!(
        event,
        HostEvent::SourceBrowse { .. }
            | HostEvent::SourceEntryAction { .. }
            | HostEvent::Command { .. }
            | HostEvent::Action { .. }
            | HostEvent::ModalSubmit { .. }
            | HostEvent::ModalCancel { .. }
            | HostEvent::SourceManage { .. }
            | HostEvent::PresetActivated
            | HostEvent::PresetDeactivated
    )
}

fn is_media_seek_tolerant_event(event: &HostEvent<serde_json::Value>) -> bool {
    matches!(
        event,
        HostEvent::SubtitleTranslateRequest { .. }
            | HostEvent::SubtitleTransferCompleted { .. }
            | HostEvent::WorkbenchRegionRequest { .. }
    )
}

pub(super) fn is_slot_command(command: &HostCommand) -> bool {
    matches!(
        command,
        HostCommand::SetSidebar { .. }
            | HostCommand::SetStatuses { .. }
            | HostCommand::SetToolbar { .. }
            | HostCommand::SetOverlay { .. }
            | HostCommand::OpenModal { .. }
            | HostCommand::CloseModal { .. }
            | HostCommand::SetTheme { .. }
            | HostCommand::SetPreset { .. }
            | HostCommand::SetWorkbenchRegion { .. }
    )
}
