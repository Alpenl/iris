pub(super) use super::plugin_state::{
    FailureKind, FaultState, PendingSend, Plugin, RunningRuntime, RuntimeSlot, StandbyState,
};
use super::{
    Catalog, Config, Inbox, Notice, PluginInfo, PluginStatus, RuntimeDependency, RuntimeState,
    STANDBY_TTL, Shared, SourceError, SourceSnapshot,
    jobs::{Completed, Work},
};
use crate::{
    actor::Status,
    diagnostics::DiagnosticSource,
    installation::{
        FaultStore, InitFailureCause, Installed, NORMAL_INIT_FAILURE_THRESHOLD, Review,
        SourceSummaryStore, UPDATE_CANDIDATE_FAILURE_THRESHOLD, UpdateCommitState,
    },
    ledger::Resource,
    pool::WorkPool,
    runtime::Control,
};
use iris_api::v2::{Capability, ErrorCode, Generation, HostEvent, Id, source::PlaybackSnapshot};
use iris_base::rt::{CancelToken, Deadline};
use std::path::PathBuf;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
pub(super) struct Window {
    pub inbox: Arc<Inbox>,
    pub snapshot: Option<PlaybackSnapshot>,
    pub generation: Generation,
}
pub(super) struct PendingReview {
    pub window: Id,
    pub cancel: CancelToken,
    pub expires: Deadline,
    pub review: Option<Review>,
}
pub(super) struct PendingUpgrade {
    pub plugin_id: Option<String>,
    pub github_repo: Option<(String, String)>,
    pub cancel: CancelToken,
}
pub(super) struct PendingUninstall {
    pub window: Id,
    pub keep_data: bool,
    // Transferred to the disk job only after every writer has stopped.
    pub record: Option<Installed>,
}
pub(super) struct Worker {
    pub shared: Arc<Shared>,
    pub config: Config,
    pub fault_store: FaultStore,
    pub summary_store: SourceSummaryStore,
    pub standby_ttl: Duration,
    pub load_pool: WorkPool,
    pub disk_pool: WorkPool,
    pub plugins: BTreeMap<String, Plugin>,
    pub windows: BTreeMap<Id, Window>,
    pub reviews: BTreeMap<Id, PendingReview>,
    pub review_slots: BTreeSet<Id>,
    pub dev_review_sources: BTreeMap<Id, PathBuf>,
    pub official_reviews: BTreeMap<String, Review>,
    pub upgrade_jobs: BTreeMap<Id, PendingUpgrade>,
    pub origins: BTreeMap<Id, super::origin::PendingOrigin>,
    pub origin_slots: BTreeSet<Id>,
    pub retiring: Vec<Control>,
    pub uninstalling: BTreeMap<String, PendingUninstall>,
    pub scanning: bool,
    pub rescan: bool,
    pub revision: u64,
    pub dirty: bool,
    pub shutdown: bool,
    pub jobs: usize,
}
impl Worker {
    pub(crate) fn new(shared: Arc<Shared>, config: Config) -> Result<Self, ErrorCode> {
        let fault_store = FaultStore::new(config.installer.root());
        let summary_store = SourceSummaryStore::new(config.runtime.state_directory.clone());
        Ok(Self {
            shared,
            config,
            fault_store,
            summary_store,
            standby_ttl: STANDBY_TTL,
            load_pool: WorkPool::new(
                "package",
                iris_base::rt::budget::PLUGIN_PACKAGE_IO_WORKERS,
                4,
            )?,
            disk_pool: WorkPool::new("setup", iris_base::rt::budget::PLUGIN_SETUP_IO_WORKERS, 8)?,
            plugins: BTreeMap::new(),
            windows: BTreeMap::new(),
            reviews: BTreeMap::new(),
            review_slots: BTreeSet::new(),
            dev_review_sources: BTreeMap::new(),
            official_reviews: BTreeMap::new(),
            upgrade_jobs: BTreeMap::new(),
            origins: BTreeMap::new(),
            origin_slots: BTreeSet::new(),
            retiring: Vec::new(),
            uninstalling: BTreeMap::new(),
            scanning: false,
            rescan: true,
            revision: 0,
            dirty: false,
            shutdown: false,
            jobs: 0,
        })
    }

    pub(crate) fn active_window(&self, id: Id) -> Option<&Window> {
        self.windows.get(&id)
    }

    pub(crate) fn active_window_mut(&mut self, id: Id) -> Option<&mut Window> {
        self.windows.get_mut(&id)
    }

    pub(crate) fn run(mut self) {
        loop {
            let (commands, completed, shutdown) = {
                let mut gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
                gate.wake = false;
                (
                    std::mem::take(&mut gate.commands),
                    std::mem::take(&mut gate.completed),
                    gate.shutdown,
                )
            };
            self.shutdown |= shutdown;
            self.close_windows();
            self.expire_reviews();
            self.expire_origins();
            // close_view publishes cancellation in the inbox before queuing a
            // replacement browse. Drain it after taking this batch, but before
            // dispatching it, so a guest never sees two simultaneous listings
            // for a window that has already closed the first one.
            self.cancellations();
            for command in commands {
                self.command(command);
            }
            for Completed { work, _lease } in completed {
                self.jobs -= 1;
                self.completed(work);
            }
            self.expire_reviews();
            self.expire_origins();
            self.poll_plugins();
            self.pump_uninstalls();
            if !self.shutdown && !self.windows.is_empty() {
                self.pump();
            }
            self.publish();
            if self.shutdown
                && self.jobs == 0
                && self.retiring.is_empty()
                && self.plugins.values().all(|p| p.control().is_none())
            {
                return;
            }
            let has_window = !self.windows.is_empty();
            let cleaning = !self.retiring.is_empty()
                || self.plugins.values().any(|p| {
                    p.wants_control_reap(has_window)
                        && p.control().is_some_and(|c| !c.is_quiescent())
                });
            let pending_attach = !self.shutdown
                && self.windows.keys().any(|win_id| {
                    self.plugins.values().any(|p| {
                        p.enabled
                            && (p.is_declarative() || p.windows.want.contains(win_id))
                            && p.control().is_some_and(|c| {
                                matches!(c.status(), Status::Ready | Status::Initializing)
                            })
                            && !p.windows.attached.contains(win_id)
                    })
                });
            let pending_drain = !self.shutdown
                && self.plugins.values().any(|p| {
                    (!p.windows.pending_sends.is_empty() || !p.init_confirmed())
                        && p.control().is_some_and(|c| c.status() == Status::Ready)
                });
            let standby_timeout = self
                .plugins
                .values()
                .filter_map(|p| p.standby_since().map(|(since, _)| since + self.standby_ttl))
                .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                .min();
            // A ready Wasm plugin without a UI window may be held alive solely by a
            // dynamic lease (`PlaybackSession`, `Task`, `Auth`, `Enhancement`) whose
            // drop does not send a hub command; poll boundedly so standby always starts.
            let lease_poll_timeout = (!self.shutdown
                && self.plugins.values().any(|p| {
                    p.standby_since().is_none()
                        && p.windows.ui.is_empty()
                        && p.control()
                            .is_some_and(|c| c.has_wasm() && c.status() == Status::Ready)
                }))
            .then(|| {
                self.standby_ttl
                    .min(Duration::from_millis(250))
                    .max(Duration::from_millis(20))
            });
            let timeout = if cleaning || pending_attach || pending_drain {
                Some(Duration::from_millis(50))
            } else {
                self.reviews
                    .values()
                    .map(|r| {
                        r.expires
                            .instant()
                            .saturating_duration_since(Instant::now())
                    })
                    .chain(
                        self.origins
                            .values()
                            .map(|r| r.expires.saturating_duration_since(Instant::now())),
                    )
                    .chain(standby_timeout)
                    .chain(lease_poll_timeout)
                    .min()
            };
            let mut gate = self.shared.gate.lock().unwrap_or_else(|e| e.into_inner());
            if !gate.wake && gate.commands.is_empty() && gate.completed.is_empty() {
                gate = if let Some(timeout) = timeout {
                    self.shared
                        .changed
                        .wait_timeout(gate, timeout)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                } else {
                    self.shared
                        .changed
                        .wait(gate)
                        .unwrap_or_else(|e| e.into_inner())
                };
            }
            drop(gate);
        }
    }

    pub(super) fn close_window(&mut self, id: Id) {
        if let Some(window) = self.windows.remove(&id) {
            let (subtitle_session_id, alive_workbenches) = {
                let mut state = window.inbox.lock();
                state.closed = true;
                for plugin in self.plugins.values() {
                    if let Ok(record) = &plugin.record {
                        state.requests.cancel_owner(&record.installation_id);
                    }
                }
                (
                    state.subtitle.session_id,
                    std::mem::take(&mut state.subtitle.alive_workbenches),
                )
            };
            self.shared
                .subtitle_transfers
                .revoke_session(subtitle_session_id);
            for wb_id in alive_workbenches {
                self.shared.subtitle_transfers.revoke_workbench(wb_id);
            }
            for plugin in self.plugins.values_mut() {
                plugin.windows.want.remove(&id);
                plugin.windows.ui.remove(&id);
                plugin
                    .windows
                    .pending_sends
                    .retain(|send| send.window != id);
                if plugin.windows.attached.remove(&id)
                    && let Some(control) = plugin.control_mut()
                {
                    let _ = control.close_window(id);
                }
            }
        }
    }

    fn close_windows(&mut self) {
        let closing: Vec<Id> = self
            .windows
            .iter()
            .filter_map(|(&id, w)| (self.shutdown || w.inbox.is_closed()).then_some(id))
            .collect();
        for id in closing {
            self.close_window(id);
        }
        if self.shutdown {
            for job in self.upgrade_jobs.values() {
                job.cancel.cancel();
            }
        }
        if self.windows.is_empty() || self.shutdown {
            let telemetry = self.config.runtime.resources.telemetry.clone();
            for plugin in self.plugins.values_mut() {
                plugin.stop_with_telemetry(&telemetry);
                // Pure declarative plugins re-apply on next window open; Wasm
                // plugins stay dormant until explicitly activated again.
                plugin.restart = !self.shutdown && plugin.enabled && plugin.is_declarative();
            }
        }
    }

    fn expire_reviews(&mut self) {
        let stale: Vec<_> = self
            .reviews
            .iter()
            .filter_map(|(id, r)| {
                (r.expires.is_expired() || !self.windows.contains_key(&r.window)).then_some(*id)
            })
            .collect();
        for id in stale {
            if let Some(review) = self.reviews.remove(&id) {
                self.dev_review_sources.remove(&id);
                let expired = review.expires.is_expired();
                let window_gone = !self.windows.contains_key(&review.window);
                if review.review.is_some() {
                    self.review_slots.remove(&id);
                }
                review.cancel.cancel();
                if window_gone
                    && !expired
                    && let Some(inner) = review.review
                    && inner.is_bundled()
                {
                    self.official_reviews
                        .insert(inner.manifest().id.clone(), inner);
                } else {
                    self.error(review.window, None, Some(id), ErrorCode::StaleHandle, None);
                }
            }
        }
    }

    fn poll_plugins(&mut self) {
        self.retiring.retain(|c| !c.is_quiescent());
        let ids: Vec<_> = self.plugins.keys().cloned().collect();
        for id in ids {
            self.poll_plugin(&id);
        }
    }

    fn poll_plugin(&mut self, id: &str) {
        self.drain_control_updates(id);
        if let Err(error) = self.refresh_sources(id) {
            self.fail_plugin(id, error);
        }
        self.advance_control_lifecycle(id);
        self.sync_plugin_status(id);
    }

    fn drain_control_updates(&mut self, id: &str) {
        let mut updates = Vec::new();
        if let Some(control) = self.plugins.get_mut(id).and_then(Plugin::control_mut) {
            for _ in 0..8 {
                let Some(update) = control.poll() else {
                    break;
                };
                updates.push(update);
            }
        }
        if updates.len() == 8 {
            self.shared.signal();
        }
        for update in updates {
            self.deliver(id, update);
        }
    }

    fn advance_control_lifecycle(&mut self, id: &str) {
        let snapshot = self
            .plugins
            .get(id)
            .and_then(Plugin::running)
            .map(|running| {
                let control = &running.control;
                (
                    control.status(),
                    control.is_actor_initialized(),
                    control.installed().commit_state == UpdateCommitState::PendingFirstUse,
                    control.pending_actor_work() == 0,
                    running.init_confirmed,
                )
            });
        let Some((status, actor_initialized, pending_first_use, no_pending_work, init_confirmed)) =
            snapshot
        else {
            return;
        };

        if let Status::Failed(error) = status {
            let was_initialized = init_confirmed || (!pending_first_use && actor_initialized);
            if !was_initialized {
                self.handle_init_failure(id, InitFailureCause::WasmFault(error));
            } else {
                self.handle_runtime_crash(id, error);
            }
            return;
        }

        if status != Status::Ready || !actor_initialized {
            return;
        }
        if !init_confirmed && (!pending_first_use || no_pending_work) {
            self.confirm_plugin_init(id);
        }
        if self.plugins.get(id).is_some_and(Plugin::init_confirmed) {
            self.drain_pending_sends(id);
            self.evaluate_standby(id);
        }
    }

    fn sync_plugin_status(&mut self, id: &str) {
        let uninstalling = self.uninstalling.contains_key(id);
        let has_window = !self.windows.is_empty();
        let dependency = self.compute_dependency(id);
        let Some(plugin) = self.plugins.get_mut(id) else {
            return;
        };
        let (status, runtime_state) = plugin.derive_states(uninstalling, dependency);
        if status != plugin.status || runtime_state != plugin.runtime_state {
            plugin.status = status;
            plugin.runtime_state = runtime_state;
            self.dirty = true;
        }
        // An ordinary control trap may leave authorized independent
        // media alive. Keep that Control until an explicit stop/reload.
        if plugin.wants_control_reap(has_window)
            && plugin.control().is_some_and(Control::is_quiescent)
        {
            plugin.runtime = RuntimeSlot::Idle;
            self.dirty = true;
        }
    }

    fn compute_dependency(&self, id: &str) -> RuntimeDependency {
        let Some(plugin) = self.plugins.get(id) else {
            return RuntimeDependency::default();
        };
        let Some(control) = plugin.control() else {
            return RuntimeDependency::default();
        };
        if !control.has_wasm() {
            return RuntimeDependency::default();
        }
        let inst_id = &control.installed().installation_id;
        let mut active_ui_windows = 0usize;
        let mut window_requests = 0usize;
        let mut pending_notices = 0usize;
        for (win_id, w) in &self.windows {
            let state = w.inbox.lock();
            if plugin.windows.ui.contains(win_id) || state.retained_session_owners.contains(inst_id)
            {
                active_ui_windows += 1;
            }
            window_requests += state.requests.in_flight_count(inst_id);
            pending_notices += state.pending_notices_for(inst_id);
        }
        let subtitle_grants = self
            .shared
            .subtitle_transfers
            .active_grant_count_for(inst_id);
        let auth_txs = control.active_auth_count();
        let pending_origins = self
            .origins
            .values()
            .filter(|o| o.installation_id() == inst_id)
            .count();
        let active_tasks = control.active_tasks_count();
        RuntimeDependency {
            active_ui_windows,
            active_streams: control.active_streams_count(),
            in_flight_requests: window_requests
                + pending_notices
                + plugin.windows.pending_sends.len()
                + plugin.windows.in_flight_transfers
                + subtitle_grants
                + auth_txs
                + pending_origins,
            background_tasks: control.pending_actor_work() + active_tasks,
        }
    }

    fn confirm_plugin_init(&mut self, id: &str) {
        let (record, version, has_wasm) = {
            let Some(control) = self.plugins.get(id).and_then(Plugin::control) else {
                return;
            };
            (
                control.installed().clone(),
                control.shared_manifest().version.clone(),
                control.has_wasm(),
            )
        };
        if !has_wasm {
            if let Some(running) = self.plugins.get_mut(id).and_then(Plugin::running_mut) {
                running.init_confirmed = true;
                self.dirty = true;
            }
            return;
        }
        if record.commit_state == UpdateCommitState::PendingFirstUse {
            let verify_res = self
                .plugins
                .get(id)
                .and_then(Plugin::control)
                .map(Control::verify_staged_storage)
                .unwrap_or(Err(ErrorCode::Cancelled));
            if let Err(err) = verify_res {
                log::warn!("failed to verify staged plugin storage for {id}: {err:?}");
                self.handle_init_failure(id, InitFailureCause::ExternalOrHost(err));
                return;
            }
            let confirmed = match self.config.installer.confirm_update(&record) {
                Ok(confirmed) => confirmed,
                Err(err) => {
                    log::warn!("failed to confirm plugin update for {id}: {err:?}");
                    self.handle_init_failure(id, InitFailureCause::ExternalOrHost(err));
                    return;
                }
            };
            let commit_res = self
                .plugins
                .get(id)
                .and_then(Plugin::control)
                .map(Control::commit_staged_storage)
                .unwrap_or(Err(ErrorCode::Cancelled));
            if let Err(err) = commit_res {
                log::warn!("failed to commit staged plugin storage for {id}: {err:?}");
                if let Some(plugin) = self.plugins.get_mut(id) {
                    if let Some(control) = plugin.control_mut() {
                        control.mark_confirmed(confirmed.clone());
                    }
                    plugin.record = Ok(confirmed);
                }
                self.handle_init_failure(id, InitFailureCause::ExternalOrHost(err));
                return;
            }
            if let Some(plugin) = self.plugins.get_mut(id) {
                if let Some(control) = plugin.control_mut() {
                    control.mark_confirmed(confirmed.clone());
                }
                if confirmed.grants.contains(&Capability::MediaSource)
                    && plugin.source_summaries.is_empty()
                {
                    plugin.source_summaries = self
                        .summary_store
                        .load_for_version(&confirmed.installation_id, confirmed.digest);
                } else if !confirmed.grants.contains(&Capability::MediaSource) {
                    let _ = SourceSummaryStore::invalidate(
                        &self.config.runtime.state_directory,
                        &confirmed.installation_id,
                    );
                }
                plugin.record = Ok(confirmed);
            }
        }
        if let Err(err) = self.fault_store.record_init_success(
            &record.installation_id,
            Some(&version),
            record.digest,
        ) {
            log::warn!("failed to clear fault record for {id} ({err:?}); preserving disk file");
        }
        if let Some(plugin) = self.plugins.get_mut(id) {
            if let Some(running) = plugin.running_mut() {
                running.init_confirmed = true;
            }
            plugin.fault = FaultState::Clear;
        }
        self.dirty = true;
    }

    pub(super) fn evaluate_standby(&mut self, id: &str) {
        let dep = self.compute_dependency(id);
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let standby_ttl = self.standby_ttl;
        let eviction_gate = {
            let Some(plugin) = self.plugins.get_mut(id) else {
                return;
            };
            if plugin.fault.failure_code().is_some() {
                return;
            }
            let Some(running) = plugin.running_mut() else {
                return;
            };
            if !running.control.has_wasm() {
                return;
            }
            if dep.is_idle() {
                if running.standby.enter(&telemetry) {
                    self.dirty = true;
                }
                if let Some((since, _)) = running.standby.since()
                    && Instant::now().duration_since(since) >= standby_ttl
                    && running.control.active_streams_count() == 0
                {
                    Some(running.control.standby_gate().clone())
                } else {
                    None
                }
            } else {
                if running.standby.leave(&telemetry).0 {
                    self.dirty = true;
                }
                None
            }
        };
        let Some(gate) = eviction_gate else {
            return;
        };
        if !gate.try_evict(|| self.compute_dependency(id).is_idle()) {
            if let Some(plugin) = self.plugins.get_mut(id)
                && plugin.clear_standby(&telemetry).0
            {
                self.dirty = true;
            }
            return;
        }
        if let Some(plugin) = self.plugins.get_mut(id) {
            // Safely reclaim ControlStore while preserving compiled Module in RuntimeEngine.
            plugin.stop_and_retire(&telemetry, &mut self.retiring);
            plugin.status = PluginStatus::Dormant;
            plugin.runtime_state = RuntimeState::Dormant;
            self.dirty = true;
        }
    }

    pub(crate) fn handle_init_failure(&mut self, id: &str, cause: InitFailureCause) {
        let error = cause.code();
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let (record_opt, version_opt, pending_sends) = {
            let Some(plugin) = self.plugins.get_mut(id) else {
                return;
            };
            let pending = std::mem::take(&mut plugin.windows.pending_sends);
            let rec = plugin.record.as_ref().ok().cloned();
            let ver = plugin.manifest.as_ref().map(|m| m.version.clone());
            plugin.stop_and_retire(&telemetry, &mut self.retiring);
            plugin.restart = false;
            (rec, ver, pending)
        };

        for send in pending_sends {
            let req_id = send.request.as_ref().map(|r| r.id);
            if let Some(req) = send.request {
                req.cancel.cancel();
                if let Some(win) = self.active_window(send.window) {
                    let _ = win
                        .inbox
                        .lock()
                        .requests
                        .fail(&req.owner, req.id, req.generation);
                }
            }
            self.error(send.window, Some(id.to_owned()), req_id, error, None);
        }

        if let Some(record) = record_opt {
            let pending_first_use = record.commit_state == UpdateCommitState::PendingFirstUse;
            let (suspended, failures) = match self.fault_store.record_init_failure(
                &record.installation_id,
                version_opt.as_deref(),
                record.digest,
                cause,
                pending_first_use,
            ) {
                Ok(entry) => (entry.suspended, entry.consecutive_init_failures),
                Err(fault_err) => {
                    log::warn!(
                        "fault store read/write failed for `{id}` ({fault_err:?}); failing closed while preserving disk file"
                    );
                    if cause.is_attributable() {
                        let threshold = if pending_first_use {
                            UPDATE_CANDIDATE_FAILURE_THRESHOLD
                        } else {
                            NORMAL_INIT_FAILURE_THRESHOLD
                        };
                        (true, threshold)
                    } else {
                        (false, 0)
                    }
                }
            };

            if pending_first_use && suspended {
                // 1st attributable failure of an update candidate: discard staged state
                // and safely revert to `previous_good` if still compliant and data-safe.
                self.shared
                    .assets
                    .invalidate_version(&record.installation_id, record.digest);
                self.shared
                    .subtitle_transfers
                    .revoke_installation(&record.installation_id);

                if let Ok(Some(restored)) = self.config.installer.rollback_failed_update(&record) {
                    let restored_meta = self.config.installer.read_package_meta(&restored, None);
                    if let Some(meta) = &restored_meta {
                        self.shared.assets.insert(
                            &restored.installation_id,
                            restored.digest,
                            meta.assets.clone(),
                        );
                    }
                    let summaries = if restored.grants.contains(&Capability::MediaSource) {
                        self.summary_store
                            .load_for_version(&restored.installation_id, restored.digest)
                    } else {
                        let _ = SourceSummaryStore::invalidate(
                            &self.config.runtime.state_directory,
                            &restored.installation_id,
                        );
                        BTreeMap::new()
                    };
                    if let Some(plugin) = self.plugins.get_mut(id) {
                        plugin.record = Ok(restored.clone());
                        plugin.manifest = restored_meta.as_ref().map(|m| m.manifest.clone());
                        plugin.workbench = restored_meta.and_then(|m| m.workbench);
                        plugin.source_summaries = summaries;
                        plugin.fault = FaultState::Clear;
                        plugin.status = PluginStatus::Dormant;
                        plugin.runtime_state = RuntimeState::Dormant;
                    }
                    self.config.runtime.resources.diagnostics.record_lifecycle(
                        id,
                        &format!(
                            "Update candidate initialization failed ({error:?}); rolled back to previous stable version"
                        ),
                    );
                    self.fail_plugin_requests(id, &record.installation_id, error);
                    self.dirty = true;
                    return;
                }
                let _ = SourceSummaryStore::invalidate(
                    &self.config.runtime.state_directory,
                    &record.installation_id,
                );
            }

            if let Some(plugin) = self.plugins.get_mut(id) {
                if suspended {
                    plugin.fault = FaultState::Suspended {
                        consecutive_init_failures: failures,
                        last_error: Some(error as i32),
                    };
                    plugin.status = PluginStatus::FaultSuspended;
                    plugin.runtime_state = RuntimeState::FaultSuspended {
                        consecutive_init_failures: failures,
                        last_error: Some(error as i32),
                    };
                } else {
                    plugin.fault = FaultState::Failed {
                        code: error,
                        kind: FailureKind::InitRetryable,
                    };
                    plugin.status = PluginStatus::Failed(error);
                    plugin.runtime_state = RuntimeState::SecurityBlocked { code: error };
                }
            }
            self.fail_plugin_requests(id, &record.installation_id, error);
        } else if let Some(plugin) = self.plugins.get_mut(id) {
            plugin.fault = FaultState::Failed {
                code: error,
                kind: FailureKind::Hard,
            };
            plugin.status = PluginStatus::Failed(error);
            plugin.runtime_state = RuntimeState::SecurityBlocked { code: error };
        }
        self.config
            .runtime
            .resources
            .diagnostics
            .record_fallback_error(
                id,
                DiagnosticSource::HostError,
                error,
                &format!("Plugin initialization failed ({error:?})"),
            );
        self.dirty = true;
    }

    fn handle_runtime_crash(&mut self, id: &str, error: ErrorCode) {
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let (inst_id, pending_sends) = {
            let Some(plugin) = self.plugins.get_mut(id) else {
                return;
            };
            if plugin.fault.failure_code().is_some() {
                return;
            }
            plugin.clear_standby(&telemetry);
            plugin.windows.ui.clear();
            plugin.windows.want.clear();
            // Never auto-replay queued side-effectful requests after a runtime crash.
            let pending = std::mem::take(&mut plugin.windows.pending_sends);
            let inst_id = plugin
                .record
                .as_ref()
                .ok()
                .map(|r| r.installation_id.clone());
            (inst_id, pending)
        };
        for send in pending_sends {
            let req_id = send.request.as_ref().map(|r| r.id);
            if let Some(req) = send.request {
                req.cancel.cancel();
                if let Some(win) = self.active_window(send.window) {
                    let _ = win
                        .inbox
                        .lock()
                        .requests
                        .fail(&req.owner, req.id, req.generation);
                }
            }
            self.error(send.window, Some(id.to_owned()), req_id, error, None);
        }
        if let Some(inst_id) = &inst_id {
            self.shared.subtitle_transfers.revoke_installation(inst_id);
        }
        if matches!(
            error,
            ErrorCode::Denied | ErrorCode::InvalidArgument | ErrorCode::BadState
        ) {
            self.fail_plugin_with_kind(id, error, FailureKind::RuntimeAutoPaused);
        } else {
            self.fail_control_with_kind(id, error, FailureKind::RuntimeAutoPaused);
        }
    }

    fn drain_pending_sends(&mut self, id: &str) {
        let mut remaining = VecDeque::new();
        let sends = {
            let Some(plugin) = self.plugins.get_mut(id) else {
                return;
            };
            if plugin.windows.pending_sends.is_empty() {
                return;
            }
            std::mem::take(&mut plugin.windows.pending_sends)
        };
        for send in sends {
            if let Some(grant) = &send.media_trigger
                && (!self
                    .windows
                    .get(&send.window)
                    .is_some_and(|w| w.inbox.lock().media_triggers.get(id) == Some(grant))
                    || !self.plugins.get(id).is_some_and(|p| {
                        p.enabled && p.record.as_ref().is_ok_and(|i| grant.matches(i))
                    }))
            {
                continue;
            }
            let is_attached = self
                .plugins
                .get(id)
                .is_some_and(|p| p.windows.attached.contains(&send.window));
            if !is_attached {
                if self.windows.contains_key(&send.window) {
                    remaining.push_back(send);
                }
                continue;
            }
            // Wait for async init work (e.g. `iris.webdav` reading saved servers
            // and emitting `SetSources`) before failing source-targeted wake events
            // with `StaleHandle`. Once async init work settles without registering
            // `source_id`, dispatch proceeds and fails cleanly with `StaleHandle`.
            let waiting_for_source =
                match &send.event {
                    HostEvent::SourceBrowse { source_id, .. }
                    | HostEvent::SourceResolve { source_id, .. }
                    | HostEvent::SourceEntryAction { source_id, .. } => {
                        let cancelled = send
                            .request
                            .as_ref()
                            .is_some_and(|r| r.cancel.is_cancelled());
                        !cancelled
                            && self.windows.contains_key(&send.window)
                            && self.plugins.get(id).and_then(Plugin::control).is_some_and(
                                |control| {
                                    !control.sources().iter().any(|s| s.id == *source_id)
                                        && control.pending_actor_work() > 0
                                },
                            )
                    }
                    _ => false,
                };
            if waiting_for_source {
                remaining.push_back(send);
                continue;
            }
            let req_id = send.request.as_ref().map(|r| r.id);
            let result = self.send_attached(
                id,
                super::dispatch::AttachedSend {
                    window: send.window,
                    event: send.event,
                    generation: send.generation,
                    request: send.request.as_ref(),
                    user_initiated: send.user_initiated,
                    attachment: send.attachment,
                },
            );
            if let Err(error) = result {
                let was_cancelled = send
                    .request
                    .as_ref()
                    .is_some_and(|r| r.cancel.is_cancelled());
                if let Some(req) = send.request {
                    req.cancel.cancel();
                    if let Some(win) = self.active_window(send.window) {
                        let _ = win
                            .inbox
                            .lock()
                            .requests
                            .fail(&req.owner, req.id, req.generation);
                    }
                }
                if !(matches!(error, ErrorCode::StaleHandle | ErrorCode::Cancelled)
                    && (req_id.is_none() || was_cancelled))
                {
                    self.error(send.window, Some(id.to_owned()), req_id, error, None);
                }
            }
        }
        if let Some(plugin) = self.plugins.get_mut(id) {
            remaining.append(&mut plugin.windows.pending_sends);
            plugin.windows.pending_sends = remaining;
        }
    }

    fn pump(&mut self) {
        if self.rescan && !self.scanning && self.uninstalling.is_empty() {
            let installer = self.config.installer.clone();
            let bootstrap = self.config.bootstrap.clone();
            let setup = self.config.runtime.clone();
            if self
                .submit(false, "scan", move || {
                    Work::Scanned(super::jobs::guarded(|| match bootstrap {
                        Some(bootstrap) => bootstrap.scan(installer, &setup, &CancelToken::new()),
                        None => installer
                            .entries_with_verified(
                                &BTreeMap::new(),
                                Some(&setup.resources.telemetry),
                            )
                            .map(|entries| super::super::official::BootstrapScan {
                                entries,
                                pending_reviews: Vec::new(),
                            }),
                    }))
                })
                .is_ok()
            {
                self.scanning = true;
                self.rescan = false;
            }
        }
        if !self.official_reviews.is_empty() {
            self.surface_official_reviews();
        }
        let window_ids: Vec<Id> = self.windows.keys().copied().collect();
        if window_ids.is_empty() {
            return;
        }
        let ids: Vec<_> = self.plugins.keys().cloned().collect();
        for id in ids {
            let plugin = &self.plugins[&id];
            if !plugin.enabled
                || self.uninstalling.contains_key(&id)
                || plugin.fault.blocks_auto_start()
            {
                continue;
            }
            let has_retiring = plugin.record.as_ref().ok().is_some_and(|rec| {
                self.retiring
                    .iter()
                    .any(|c| c.installed().installation_id == rec.installation_id)
            });
            let should_load = plugin.restart || !plugin.windows.want.is_empty();
            if plugin.is_idle()
                && should_load
                && !has_retiring
                && self.plugins.values().filter(|p| p.is_loading()).count() < 2
            {
                self.start_load(&id);
            }
            let is_declarative = self.plugins[&id].is_declarative();
            if self.plugins[&id]
                .control()
                .is_some_and(|c| matches!(c.status(), Status::Ready | Status::Initializing))
            {
                for &window_id in &window_ids {
                    if is_declarative || self.plugins[&id].windows.want.contains(&window_id) {
                        self.attach_window(&id, window_id);
                    }
                }
            }
        }
    }

    pub(crate) fn publish(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.revision = self.revision.saturating_add(1);
        let catalog = Arc::new(Catalog {
            revision: self.revision,
            plugins: self
                .plugins
                .iter()
                .map(|(id, plugin)| {
                    let summaries = if plugin.enabled
                        && plugin
                            .record
                            .as_ref()
                            .is_ok_and(|r| r.grants.contains(&Capability::MediaSource))
                    {
                        plugin.source_summaries.clone()
                    } else {
                        BTreeMap::new()
                    };
                    let live_binding = plugin.binding().filter(|b| b.is_live());
                    PluginInfo {
                        id: id.clone(),
                        enabled: plugin.enabled,
                        status: plugin.status,
                        runtime_state: plugin.runtime_state.clone(),
                        runtime_auto_paused: plugin.fault.is_runtime_auto_paused(),
                        installed: plugin.record.as_ref().ok().cloned(),
                        manifest: live_binding
                            .map(|b| b.manifest.clone())
                            .or_else(|| plugin.manifest.clone()),
                        workbench: live_binding
                            .and_then(|b| b.workbench.clone())
                            .or_else(|| plugin.workbench.clone()),
                        binding: live_binding.cloned(),
                        sources: plugin.sources().cloned(),
                        source_summaries: summaries,
                    }
                })
                .collect(),
        });
        *self
            .shared
            .catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = catalog.clone();
        for (&win_id, window) in &self.windows {
            let allowed: BTreeSet<_> = self
                .plugins
                .values()
                .filter(|p| {
                    p.enabled
                        && !matches!(
                            p.status,
                            PluginStatus::Failed(_)
                                | PluginStatus::Stopping
                                | PluginStatus::Disabled
                        )
                        && p.windows.attached.contains(&win_id)
                })
                .filter_map(|p| {
                    p.binding()
                        .filter(|b| b.is_live())
                        .map(|b| b.installed.installation_id.as_str())
                })
                .collect();
            let should_wake = {
                let mut state = window.inbox.lock();
                state.media_triggers.retain(|id, grant| {
                    catalog.plugins.iter().any(|info| {
                        info.id == *id
                            && info.allows_media_trigger()
                            && info.installed.as_ref().is_some_and(|r| grant.matches(r))
                    })
                });
                state.ready.retain(|id| allowed.contains(id.as_str()));
                state.access.retain(|id, _| allowed.contains(id.as_str()));
                if state.closed || state.wake_pending {
                    false
                } else {
                    state.wake_pending = true;
                    true
                }
            };
            if should_wake {
                let _ = window.inbox.wake.unbounded_send(());
            }
        }
    }

    pub(crate) fn source_error(&self, window: Id, plugin: String, request: Id, error: SourceError) {
        if let Some(window) = self.active_window(window)
            && let Err(err) = window.inbox.push(Notice::SourceError {
                plugin,
                request,
                error,
            })
        {
            log::warn!("failed to deliver plugin source error notice: {err:?}");
        }
    }

    pub(crate) fn error(
        &self,
        window: Id,
        plugin: Option<String>,
        request: Option<Id>,
        code: ErrorCode,
        message: Option<String>,
    ) {
        if let Some(window) = self.active_window(window)
            && let Err(err) = window.inbox.push(Notice::Error {
                plugin,
                request,
                code,
                message,
            })
        {
            log::warn!("failed to deliver plugin error notice ({code:?}): {err:?}");
        }
    }

    pub(crate) fn fail_plugin(&mut self, id: &str, error: ErrorCode) {
        self.fail_plugin_with_kind(id, error, FailureKind::Hard);
    }

    fn fail_plugin_with_kind(&mut self, id: &str, error: ErrorCode, kind: FailureKind) {
        self.config
            .runtime
            .resources
            .diagnostics
            .record_fallback_error(
                id,
                DiagnosticSource::HostError,
                error,
                &format!("Plugin execution failed and stopped ({error:?})"),
            );
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let mut installation_id = None;
        if let Some(plugin) = self.plugins.get_mut(id) {
            plugin.stop_with_telemetry(&telemetry);
            plugin.restart = false;
            plugin.status = PluginStatus::Failed(error);
            plugin.runtime_state = RuntimeState::SecurityBlocked { code: error };
            plugin.fault = FaultState::Failed { code: error, kind };
            self.dirty = true;
            if let Ok(record) = &plugin.record {
                installation_id = Some(record.installation_id.clone());
            }
        }
        if let Some(installation_id) = installation_id {
            self.shared
                .subtitle_transfers
                .revoke_installation(&installation_id);
            self.fail_plugin_requests(id, &installation_id, error);
        }
    }

    /// Marks a plugin's control actor failed without revoking its `Binding` or
    /// stopping already-admitted `Playback` relays, while cancelling stranded
    /// `SourceRequests` and clearing window readiness.
    fn fail_control_with_kind(&mut self, id: &str, error: ErrorCode, kind: FailureKind) {
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let mut installation_id = None;
        if let Some(plugin) = self.plugins.get_mut(id) {
            if plugin.fault.failure_code().is_some() {
                return;
            }
            self.config
                .runtime
                .resources
                .diagnostics
                .record_fallback_error(
                    id,
                    DiagnosticSource::HostError,
                    error,
                    &format!("Plugin control plane faulted ({error:?})"),
                );
            plugin.clear_standby(&telemetry);
            plugin.restart = false;
            plugin.status = PluginStatus::Failed(error);
            plugin.runtime_state = RuntimeState::SecurityBlocked { code: error };
            plugin.fault = FaultState::Failed { code: error, kind };
            if let Some(running) = plugin.running_mut() {
                running.sources = None;
            }
            self.dirty = true;
            if let Ok(record) = &plugin.record {
                installation_id = Some(record.installation_id.clone());
            }
        }
        if let Some(installation_id) = installation_id {
            self.fail_plugin_requests(id, &installation_id, error);
        }
    }

    pub(crate) fn cancel_upgrade_jobs(&self, plugin: &str) {
        let repo = self
            .plugins
            .get(plugin)
            .and_then(|p| p.record.as_ref().ok())
            .and_then(|r| r.github.as_ref())
            .map(|gh| (gh.owner.to_ascii_lowercase(), gh.repo.to_ascii_lowercase()));
        for job in self.upgrade_jobs.values() {
            if job.plugin_id.as_deref() == Some(plugin)
                || (repo.is_some() && job.github_repo == repo)
            {
                job.cancel.cancel();
            }
        }
    }

    pub(crate) fn fail_plugin_requests(&self, id: &str, installation_id: &str, error: ErrorCode) {
        for (&window_id, window) in &self.windows {
            let ids = {
                let mut state = window.inbox.lock();
                let ready_playback_ids: BTreeSet<Id> = state
                    .notices
                    .iter()
                    .filter_map(|n| match n {
                        Notice::Playback { ticket, .. } => Some(ticket.id),
                        _ => None,
                    })
                    .collect();
                state
                    .requests
                    .cancel_owner(installation_id)
                    .into_iter()
                    .filter(|req_id| !ready_playback_ids.contains(req_id))
                    .collect::<Vec<_>>()
            };
            for req_id in ids {
                self.error(window_id, Some(id.to_owned()), Some(req_id), error, None);
            }
        }
    }

    fn refresh_sources(&mut self, id: &str) -> Result<(), ErrorCode> {
        let Some(plugin) = self.plugins.get_mut(id) else {
            return Ok(());
        };
        if plugin.fault.failure_code().is_some() {
            return Ok(());
        }
        let Some(running) = plugin.running_mut() else {
            return Ok(());
        };
        if !running.binding.as_ref().is_some_and(|b| b.is_live()) {
            return Ok(());
        }
        let sources = running.control.sources();
        if running
            .sources
            .as_ref()
            .is_some_and(|s| s.sources == sources)
        {
            return Ok(());
        }
        let bytes = estimate_sources_bytes(sources)?;
        let lease = self.shared.ledger.reserve(
            &running.control.installed().installation_id,
            &[(Resource::HostBytes, bytes * 32 + 4096)],
        )?;
        running.sources = Some(Arc::new(SourceSnapshot {
            sources: sources.to_vec(),
            _lease: lease,
        }));
        self.dirty = true;
        Ok(())
    }
}

fn estimate_sources_bytes(
    sources: &[iris_api::v2::source::SourceDescriptor],
) -> Result<u64, ErrorCode> {
    let mut total: usize = 2;
    for s in sources {
        total = total
            .saturating_add(160)
            .saturating_add(s.id.len())
            .saturating_add(s.name.len())
            .saturating_add(s.subtitle.as_ref().map_or(0, String::len))
            .saturating_add(s.icon.as_ref().map_or(0, String::len))
            .saturating_add(s.badge.as_ref().map_or(0, String::len))
            .saturating_add(s.auth_command_id.as_ref().map_or(0, String::len));
        if total > iris_api::v2::MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
    }
    Ok(total as u64)
}
