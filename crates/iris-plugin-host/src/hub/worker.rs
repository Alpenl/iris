pub(super) use super::plugin_state::{
    FailureKind, FaultState, PendingSend, PendingUninstall, Plugin, RunningRuntime, RuntimeSlot,
    StandbyState,
};
use super::{
    Catalog, Config, Inbox, Notice, PluginInfo, PluginStatus, RuntimeDependency, STANDBY_TTL,
    Shared, SourceError, SourceSnapshot,
    jobs::{Completed, Work},
    origin::OriginReviewMeta,
    review_slots::{ReviewPhase, ReviewTable},
};
use crate::{
    actor::Status,
    diagnostics::DiagnosticSource,
    installation::{
        FaultStore, InitFailureCause, Installed, NORMAL_INIT_FAILURE_THRESHOLD, Review,
        SourceSummaryStore, UPDATE_CANDIDATE_FAILURE_THRESHOLD, UpdateCommitState,
    },
    ledger::Resource,
    network::consent::OriginReview,
    pool::WorkPool,
    requests::RequestTicket,
    runtime::Control,
};
use iris_api::v2::{Capability, ErrorCode, Generation, HostEvent, Id, source::PlaybackSnapshot};
use iris_base::rt::CancelToken;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
pub(super) struct Window {
    pub inbox: Arc<Inbox>,
    pub snapshot: Option<PlaybackSnapshot>,
    pub generation: Generation,
}
pub(super) struct PackageReviewMeta {
    pub cancel: CancelToken,
    pub dev_source: Option<PathBuf>,
}
pub(super) enum UpgradeTarget {
    DevPlugin(String),
    GithubRepo { owner: String, repo: String },
}
pub(super) struct PendingUpgrade {
    pub target: UpgradeTarget,
    pub cancel: CancelToken,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScanState {
    Idle,
    Pending,
    Running { rescan_queued: bool },
}
impl ScanState {
    pub(super) fn is_running(self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub(super) fn should_start(self) -> bool {
        matches!(self, Self::Pending)
    }

    pub(super) fn request_rescan(&mut self) {
        match self {
            Self::Idle => *self = Self::Pending,
            Self::Pending => {}
            Self::Running { rescan_queued } => *rescan_queued = true,
        }
    }

    pub(super) fn mark_started(&mut self) {
        *self = Self::Running {
            rescan_queued: false,
        };
    }

    /// A completed disk scan can describe the installation before a retry,
    /// rollback, confirmation, or replacement. Coalesce changes into one new scan.
    pub(super) fn invalidate_running(&mut self) {
        if let Self::Running { rescan_queued } = self {
            *rescan_queued = true;
        }
    }

    pub(super) fn finish_current(&mut self) -> bool {
        if matches!(
            self,
            Self::Running {
                rescan_queued: true
            }
        ) {
            *self = Self::Pending;
            false
        } else {
            *self = Self::Idle;
            true
        }
    }
}
pub(super) struct Worker {
    pub shared: Arc<Shared>,
    pub config: Config,
    pub fault_store: FaultStore,
    pub summary_store: SourceSummaryStore,
    pub standby_ttl: Duration,
    pub load_pool: WorkPool,
    pub disk_pool: WorkPool,
    pub preview_pool: WorkPool,
    pub plugins: BTreeMap<String, Plugin>,
    pub windows: BTreeMap<Id, Window>,
    pub reviews: ReviewTable<PackageReviewMeta, Review>,
    pub official_reviews: BTreeMap<String, Review>,
    pub upgrade_jobs: BTreeMap<Id, PendingUpgrade>,
    pub origins: ReviewTable<OriginReviewMeta, OriginReview>,
    pub retiring: Vec<Control>,
    pub scan_state: ScanState,
    pub last_published: Arc<Catalog>,
    pub revision: u64,
    pub dirty: bool,
    pub shutdown: bool,
    pub jobs: usize,
}
impl Worker {
    pub(crate) fn new(shared: Arc<Shared>, config: Config) -> Result<Self, ErrorCode> {
        let fault_store = config.installer.fault_store().clone();
        let summary_store = SourceSummaryStore::new(config.runtime.state_directory.clone());
        let last_published = shared
            .catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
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
            // Two pending directional previews must never occupy both control
            // slots while foreground SourceResolve is waiting for its headers.
            preview_pool: WorkPool::new(
                "preview",
                iris_base::rt::budget::PLUGIN_VIDEO_PREVIEW_WORKERS,
                8,
            )?,
            plugins: BTreeMap::new(),
            windows: BTreeMap::new(),
            reviews: ReviewTable::new(2),
            official_reviews: BTreeMap::new(),
            upgrade_jobs: BTreeMap::new(),
            origins: ReviewTable::new(2),
            retiring: Vec::new(),
            scan_state: ScanState::Pending,
            last_published,
            revision: 0,
            dirty: false,
            shutdown: false,
            jobs: 0,
        })
    }

    pub(super) fn has_uninstalling(&self) -> bool {
        self.plugins.values().any(Plugin::is_uninstalling)
    }

    pub(super) fn is_uninstalling(&self, id: &str) -> bool {
        self.plugins.get(id).is_some_and(Plugin::is_uninstalling)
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
            let retry_attach = self.pump();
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
            let pending_drain = !self.shutdown
                && self.plugins.values().any(|p| {
                    (!p.init_confirmed()
                        || p.windows
                            .pending_sends
                            .iter()
                            .any(|send| p.windows.attached.contains(&send.window)))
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
            let timeout = if cleaning || retry_attach || pending_drain {
                Some(Duration::from_millis(50))
            } else {
                self.reviews
                    .next_deadline()
                    .into_iter()
                    .chain(self.origins.next_deadline())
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
                if let Some(running) = plugin.running_mut() {
                    running.standby.remove_window(id);
                }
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
                if !plugin.is_idle() {
                    plugin.stop_with_telemetry(&telemetry);
                }
                // Pure declarative plugins re-apply on next window open; Wasm
                // plugins stay dormant until explicitly activated again.
                plugin.restart = !self.shutdown && plugin.enabled && plugin.is_declarative();
            }
        }
    }

    fn expire_reviews(&mut self) {
        let windows = &self.windows;
        let stale = self
            .reviews
            .drain_expired(|slot| slot.expires.is_expired() || !windows.contains_key(&slot.window));
        for (id, slot) in stale {
            let expired = slot.expires.is_expired();
            let window_gone = !self.windows.contains_key(&slot.window);
            slot.meta.cancel.cancel();
            if window_gone
                && !expired
                && let ReviewPhase::AwaitingConfirm(inner) = slot.phase
                && inner.is_bundled()
            {
                self.official_reviews
                    .insert(inner.manifest().id.clone(), inner);
            } else {
                self.error(slot.window, None, Some(id), ErrorCode::StaleHandle, None);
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
        if let Some(plugin) = self.plugins.get_mut(id) {
            self.dirty |= plugin.reap_quiescent_control(!self.windows.is_empty());
        }
        if self.dirty {
            return;
        }
        let dependency = self.compute_dependency(id);
        let Some(plugin) = self.plugins.get(id) else {
            return;
        };
        let (status, runtime_state) = plugin.derive_states(dependency);
        let unchanged = self
            .last_published
            .plugins
            .iter()
            .find(|info| info.id == id)
            .is_some_and(|info| info.status == status && info.runtime_state == runtime_state);
        if !unchanged {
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
            .active_values()
            .filter(|slot| slot.meta.installation_id() == inst_id)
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
            self.scan_state.invalidate_running();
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

    /// Leaves standby for `id` and replays the latest `StateChanged` snapshot to
    /// every attached window that missed a media/state update while in standby.
    /// Returns `true` if the plugin was in standby.
    pub(super) fn leave_standby_and_replay(&mut self, id: &str) -> bool {
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let (was_standby, missed_windows) = match self.plugins.get_mut(id) {
            Some(plugin) => plugin.clear_standby(&telemetry),
            None => return false,
        };
        if !was_standby {
            return false;
        }
        self.dirty = true;
        if missed_windows.is_empty() {
            return true;
        }
        let Some(plugin) = self.plugins.get(id) else {
            return true;
        };
        let Some(control) = plugin.control() else {
            return true;
        };
        if control.status() != Status::Ready {
            return true;
        }
        let can_read_state = control.installed().grants.contains(&Capability::ReadState)
            || control
                .installed()
                .grants
                .contains(&Capability::ReadChapters);
        if !can_read_state {
            return true;
        }
        for window_id in missed_windows {
            if !plugin.windows.attached.contains(&window_id) {
                continue;
            }
            let Some(win) = self.windows.get(&window_id) else {
                continue;
            };
            let snapshot = win.snapshot.clone().unwrap_or_default();
            let _ = control.send(
                window_id,
                HostEvent::StateChanged {
                    generation: win.generation,
                    snapshot,
                },
            );
        }
        true
    }

    pub(super) fn evaluate_standby(&mut self, id: &str) {
        let dep = self.compute_dependency(id);
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let standby_ttl = self.standby_ttl;
        enum StandbyAction {
            None,
            Leave,
            Evict(Arc<crate::runtime::StandbyGate>),
        }
        let action = {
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
                    StandbyAction::Evict(running.control.standby_gate().clone())
                } else {
                    StandbyAction::None
                }
            } else if running.standby.is_standby() {
                StandbyAction::Leave
            } else {
                StandbyAction::None
            }
        };
        let gate = match action {
            StandbyAction::None => return,
            StandbyAction::Leave => {
                self.leave_standby_and_replay(id);
                return;
            }
            StandbyAction::Evict(gate) => gate,
        };
        if !gate.try_evict(|| self.compute_dependency(id).is_idle()) {
            self.leave_standby_and_replay(id);
            return;
        }
        if let Some(plugin) = self.plugins.get_mut(id) {
            // Safely reclaim ControlStore while preserving compiled Module in RuntimeEngine.
            plugin.stop_and_retire(&telemetry, &mut self.retiring);
            self.dirty = true;
        }
    }

    pub(super) fn fail_pending_request(
        &self,
        window: Id,
        plugin: &str,
        request: Option<Arc<RequestTicket>>,
        submission: Option<std::sync::Weak<()>>,
        error: ErrorCode,
        suppress_stale_or_cancelled: bool,
    ) {
        if let Some(submission) = submission {
            self.push_window_notice(
                window,
                Notice::ModalError {
                    plugin: plugin.to_owned(),
                    submission,
                    code: error,
                },
            );
            return;
        }
        let req_id = if let Some(req) = request {
            let Some(win) = self.active_window(window) else {
                req.cancel.cancel();
                return;
            };
            if win.inbox.lock().requests.cancel_request(&req.owner, req.id) != Ok(true) {
                return;
            }
            Some(req.id)
        } else {
            if suppress_stale_or_cancelled
                && matches!(error, ErrorCode::StaleHandle | ErrorCode::Cancelled)
            {
                return;
            }
            None
        };
        self.error(window, Some(plugin.to_owned()), req_id, error, None);
    }

    pub(super) fn is_waiting_for_source(
        control: &Control,
        event: &HostEvent<serde_json::Value>,
        request: Option<&Arc<RequestTicket>>,
    ) -> bool {
        match event {
            HostEvent::SourceBrowse { source_id, .. }
            | HostEvent::SourceResolve { source_id, .. }
            | HostEvent::SourceEntryAction { source_id, .. } => {
                let cancelled = request.is_some_and(|r| r.cancel.is_cancelled());
                !cancelled
                    && !control.sources().iter().any(|s| s.id == *source_id)
                    && control.pending_actor_work() > 0
            }
            _ => false,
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
            self.fail_pending_request(
                send.window,
                id,
                send.request,
                send.origin.modal_submission(),
                error,
                false,
            );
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
                    self.scan_state.invalidate_running();
                    let recovered_fault = self.installation_fault(&restored);
                    let restored_meta = self.config.installer.read_package_meta(&restored, None);
                    if let Some(meta) = &restored_meta {
                        self.shared.assets.insert(
                            &restored.installation_id,
                            restored.digest,
                            meta.assets.clone(),
                        );
                    }
                    let summaries = self.load_or_invalidate_summaries(&restored);
                    if let Some(plugin) = self.plugins.get_mut(id) {
                        plugin.record = Ok(restored.clone());
                        plugin.manifest = restored_meta.as_ref().map(|m| m.manifest.clone());
                        plugin.workbench = restored_meta.and_then(|m| m.workbench);
                        plugin.source_summaries = summaries;
                        plugin.fault = recovered_fault;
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
                } else {
                    plugin.fault = FaultState::Failed {
                        code: error,
                        kind: FailureKind::InitRetryable,
                    };
                }
            }
            self.fail_plugin_requests(id, &record.installation_id, error);
        } else if let Some(plugin) = self.plugins.get_mut(id) {
            plugin.fault = FaultState::Failed {
                code: error,
                kind: FailureKind::Hard,
            };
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
            self.fail_pending_request(
                send.window,
                id,
                send.request,
                send.origin.modal_submission(),
                error,
                false,
            );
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
            // An obsolete request must not occupy a slot while a different
            // installation attaches or waits for its own source descriptors.
            let plugin = &self.plugins[id];
            if send
                .request
                .as_ref()
                .is_some_and(|r| r.cancel.is_cancelled())
                || !send
                    .origin
                    .accepts_installation(plugin.record.as_ref().ok())
                || !send.origin.accepts_binding(plugin.binding())
            {
                self.fail_pending_request(
                    send.window,
                    id,
                    send.request,
                    send.origin.modal_submission(),
                    ErrorCode::StaleHandle,
                    true,
                );
                continue;
            }
            if !plugin.windows.attached.contains(&send.window) {
                if self.windows.contains_key(&send.window) {
                    remaining.push_back(send);
                }
                continue;
            }
            // Wait for async init work (e.g. `iris.webdav` reading saved servers
            // and emitting `SetSources`) before failing source-targeted wake events
            // with `StaleHandle`. Once async init work settles without registering
            // `source_id`, dispatch proceeds and fails cleanly with `StaleHandle`.
            let waiting_for_source = self.windows.contains_key(&send.window)
                && plugin.control().is_some_and(|control| {
                    Self::is_waiting_for_source(control, &send.event, send.request.as_ref())
                });
            if waiting_for_source {
                remaining.push_back(send);
                continue;
            }
            let submission = send.origin.modal_submission();
            let result = self.send_attached(
                id,
                super::dispatch::AttachedSend {
                    queue_revision: send.queue_revision,
                    window: send.window,
                    event: send.event,
                    generation: send.generation,
                    request: send.request.as_ref(),
                    origin: send.origin,
                    attachment: send.attachment,
                },
            );
            if let Err(error) = result {
                self.fail_pending_request(send.window, id, send.request, submission, error, true);
            }
        }
        if let Some(plugin) = self.plugins.get_mut(id) {
            remaining.append(&mut plugin.windows.pending_sends);
            plugin.windows.pending_sends = remaining;
        }
    }

    fn pump(&mut self) -> bool {
        if self.shutdown || self.windows.is_empty() {
            return false;
        }
        if self.scan_state.should_start() && !self.has_uninstalling() {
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
                self.scan_state.mark_started();
            }
        }
        if !self.official_reviews.is_empty() {
            self.surface_official_reviews();
        }
        let window_ids: Vec<Id> = self.windows.keys().copied().collect();
        let mut retry_attach = false;
        let ids: Vec<_> = self.plugins.keys().cloned().collect();
        for id in ids {
            let plugin = &self.plugins[&id];
            if !plugin.enabled || plugin.is_uninstalling() || plugin.fault.blocks_auto_start() {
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
                        retry_attach |= self.attach_window(&id, window_id);
                    }
                }
            }
        }
        retry_attach
    }

    pub(crate) fn publish(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        // Reap any quiescent controls BEFORE deriving published states so a stopped
        // quiescent control is never published as `Stopping` for an already-`Idle` slot.
        let has_window = !self.windows.is_empty();
        for plugin in self.plugins.values_mut() {
            plugin.reap_quiescent_control(has_window);
        }
        self.revision = self.revision.saturating_add(1);
        let plugins: Vec<PluginInfo> = self
            .plugins
            .iter()
            .map(|(id, plugin)| {
                let dependency = self.compute_dependency(id);
                let (status, runtime_state) = plugin.derive_states(dependency);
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
                    activation: plugin.activation.clone(),
                    enabled: plugin.enabled,
                    status,
                    runtime_state,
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
            .collect();
        let catalog = Arc::new(Catalog {
            revision: self.revision,
            plugins,
        });
        self.last_published = catalog.clone();
        *self
            .shared
            .catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = catalog.clone();
        for (&win_id, window) in &self.windows {
            let allowed: BTreeSet<&str> = catalog
                .plugins
                .iter()
                .filter(|info| {
                    info.enabled
                        && !matches!(
                            info.status,
                            PluginStatus::Failed(_)
                                | PluginStatus::Stopping
                                | PluginStatus::Disabled
                        )
                        && self
                            .plugins
                            .get(&info.id)
                            .is_some_and(|p| p.windows.attached.contains(&win_id))
                })
                .filter_map(|info| {
                    info.binding
                        .as_ref()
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

    pub(super) fn load_or_invalidate_summaries(
        &self,
        installed: &Installed,
    ) -> BTreeMap<String, Vec<iris_api::v2::SourceEntrySummary>> {
        if !installed.grants.contains(&Capability::MediaSource) {
            let _ = SourceSummaryStore::invalidate(
                &self.config.runtime.state_directory,
                &installed.installation_id,
            );
            BTreeMap::new()
        } else if installed.commit_state != UpdateCommitState::Confirmed {
            // Keep `previous_good`'s digest-pinned summary file intact on disk
            // until the update is confirmed or rolled back.
            BTreeMap::new()
        } else {
            self.summary_store
                .load_for_version(&installed.installation_id, installed.digest)
        }
    }

    pub(super) fn push_window_notice(&self, window: Id, notice: Notice) {
        if let Some(win) = self.active_window(window)
            && let Err(err) = win.inbox.push(notice)
        {
            log::warn!("failed to deliver plugin window notice: {err:?}");
        }
    }

    pub(crate) fn source_error(&self, window: Id, plugin: String, request: Id, error: SourceError) {
        self.push_window_notice(
            window,
            Notice::SourceError {
                plugin,
                request,
                error,
            },
        );
    }

    pub(crate) fn error(
        &self,
        window: Id,
        plugin: Option<String>,
        request: Option<Id>,
        code: ErrorCode,
        message: Option<String>,
    ) {
        self.push_window_notice(
            window,
            Notice::Error {
                plugin,
                request,
                code,
                message,
            },
        );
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
            let matches = match &job.target {
                UpgradeTarget::DevPlugin(id) => id == plugin,
                UpgradeTarget::GithubRepo { owner, repo: r } => repo
                    .as_ref()
                    .is_some_and(|(o, name)| o == owner && name == r),
            };
            if matches {
                job.cancel.cancel();
            }
        }
    }

    pub(crate) fn revoke_installation_resources(
        &self,
        plugin_id: &str,
        inst_id: &str,
        invalidate_assets: bool,
    ) {
        if invalidate_assets {
            self.shared.assets.invalidate_installation(inst_id);
        }
        self.shared.subtitle_transfers.revoke_installation(inst_id);
        self.fail_plugin_requests(plugin_id, inst_id, ErrorCode::Cancelled);
    }

    pub(crate) fn fail_plugin_requests(&self, id: &str, installation_id: &str, error: ErrorCode) {
        for (&window_id, window) in &self.windows {
            let ids = {
                let mut state = window.inbox.lock();
                let super::InboxState {
                    requests, notices, ..
                } = &mut *state;
                let mut reported = BTreeSet::new();
                for notice in notices {
                    notice.check_source_reply(requests, |binding| {
                        (binding.installed.installation_id == installation_id).then_some(error)
                    });
                    // Only a failure for this plugin can satisfy its pending
                    // source request, including a failed origin review.
                    if let Notice::SourceError {
                        plugin, request, ..
                    }
                    | Notice::Error {
                        plugin: Some(plugin),
                        request: Some(request),
                        ..
                    } = notice
                        && plugin == id
                    {
                        reported.insert(*request);
                    }
                }
                let mut pending = requests.cancel_owner(installation_id);
                pending.retain(|id| !reported.contains(id));
                pending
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
        let dynamic = running.control.has_dynamic_sources();
        if running
            .sources
            .as_ref()
            .is_some_and(|s| s.dynamic == dynamic && s.sources == sources)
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
            dynamic,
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

#[cfg(test)]
mod state_machine_tests {
    use super::super::{
        Binding, Catalog, Client, Command, Config, Connection, Gate, Hub, Inbox, InboxState,
        Notice, PluginStatus, RuntimeState, Shared, SubtitleWindowState, origin::OriginReviewMeta,
        review_slots::ReviewPhase,
    };
    use super::*;
    use crate::{
        installation::{Approval, Installed, Installer},
        network::{NetworkGrant, consent::OriginStore},
        package::{AssetStore, Package},
        requests::{BrowseTarget, SourceRequests},
        runtime::{Control, Resources, Setup},
        subtitle_transfer::SubtitleTransferRegistry,
    };
    use futures::channel::mpsc::{UnboundedReceiver, unbounded};
    use iris_api::v2::{NetworkDeclaration, SourceEntrySummary};
    use iris_core::vault::CredentialVault;
    use std::io::{Cursor, Write};

    struct HubRig {
        root: PathBuf,
        resources: Resources,
        worker: Worker,
        inboxes: Vec<Arc<Inbox>>,
    }

    impl HubRig {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "iris-hub-sm-{label}-{}-{}",
                std::process::id(),
                crate::instance::next_id().unwrap()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let resources = Resources::new().unwrap();
            let installer = Installer::new(
                root.join("plugins"),
                root.join("state"),
                resources.ledger.clone(),
            );
            let setup = Setup {
                resources: resources.clone(),
                state_directory: root.join("state"),
                temporary_directory: root.join("temp"),
                vault: CredentialVault::in_memory(),
                wake: Arc::new(|| {}),
            };
            let lease = resources
                .ledger
                .reserve("host-coordinator", &[(Resource::HostBytes, 32 << 20)])
                .unwrap();
            let shared = Arc::new(Shared {
                gate: std::sync::Mutex::new(Gate {
                    diagnostics: resources.diagnostics.clone(),
                    ..Gate::default()
                }),
                changed: std::sync::Condvar::new(),
                catalog: std::sync::Mutex::new(Arc::new(Catalog {
                    revision: 0,
                    plugins: Vec::new(),
                })),
                ledger: resources.ledger.clone(),
                assets: AssetStore::default(),
                subtitle_transfers: SubtitleTransferRegistry::default(),
                _lease: lease,
            });
            let worker = Worker::new(
                shared,
                Config {
                    bootstrap: None,
                    installer,
                    runtime: setup,
                    disabled: BTreeSet::new(),
                },
            )
            .unwrap();
            Self {
                root,
                resources,
                worker,
                inboxes: Vec::new(),
            }
        }

        fn open_window(&mut self, id: Id, generation: Generation) -> Arc<Inbox> {
            self.open_window_with_wake(id, generation).0
        }

        fn open_window_with_wake(
            &mut self,
            id: Id,
            generation: Generation,
        ) -> (Arc<Inbox>, UnboundedReceiver<()>) {
            let (wake, rx) = unbounded();
            let lease = self
                .resources
                .ledger
                .reserve("host-coordinator", &[(Resource::HostBytes, 4 << 20)])
                .unwrap();
            let inbox = Arc::new(Inbox {
                id,
                queue_revision: Default::default(),
                state: std::sync::Mutex::new(InboxState {
                    media_triggers: BTreeMap::new(),
                    generation,
                    subtitle: SubtitleWindowState {
                        session_id: id,
                        media_id: generation.media,
                        track_id: None,
                        track_revisions: BTreeMap::new(),
                        alive_workbenches: BTreeSet::new(),
                    },
                    ready: BTreeSet::new(),
                    retained_session_owners: BTreeSet::new(),
                    access: BTreeMap::new(),
                    requests: SourceRequests::new(self.resources.ledger.clone()),
                    cancelled: BTreeMap::new(),
                    faults: BTreeMap::new(),
                    notices: VecDeque::new(),
                    reserved_replay: 0,
                    lifecycle_overflow: false,
                    closed: false,
                    wake_pending: false,
                }),
                wake,
                _lease: lease,
            });
            self.worker.command(Command::Open(inbox.clone()));
            self.worker.command(Command::Snapshot {
                window: id,
                generation,
                snapshot: Box::default(),
            });
            self.inboxes.push(inbox.clone());
            (inbox, rx)
        }

        fn install_plugin(
            &mut self,
            plugin_id: &str,
            wasm: Option<&[u8]>,
            perms: &[Capability],
        ) -> Installed {
            let perm_names: Vec<serde_json::Value> = perms
                .iter()
                .map(|c| serde_json::to_value(c).unwrap())
                .collect();
            let manifest = serde_json::json!({
                "id": plugin_id,
                "name": plugin_id,
                "version": "1.0.0",
                "api_version": iris_api::PLUGIN_API_VERSION,
                "protocol": 2,
                "abi": 2,
                "entry": wasm.map(|_| "plugin.wasm"),
                "permissions": perm_names,
                "theme": if wasm.is_none() { Some(serde_json::json!({"name": "T", "accent": "#112233"})) } else { None },
            });
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("plugin.json", opts).unwrap();
            zip.write_all(&serde_json::to_vec(&manifest).unwrap())
                .unwrap();
            if let Some(wasm) = wasm {
                zip.start_file("plugin.wasm", opts).unwrap();
                zip.write_all(wasm).unwrap();
            }
            let bytes = zip.finish().unwrap().into_inner();
            let pkg = Package::from_zip(&bytes, crate::package::Provenance::User).unwrap();
            let installed = self
                .worker
                .config
                .installer
                .install(
                    &bytes,
                    Approval {
                        digest: pkg.digest,
                        grants: perms.iter().copied().collect(),
                        network: NetworkDeclaration::default(),
                        local_files: vec![],
                        subtitle_transfer: None,
                        previous: None,
                    },
                )
                .unwrap();
            let meta = self
                .worker
                .config
                .installer
                .read_package_meta(&installed, None);
            self.worker.apply_installed_record(&installed, meta, true);
            installed
        }

        fn load_control_sync(&self, installed: &Installed) -> Control {
            Control::load(
                &self.worker.config.installer,
                installed.clone(),
                self.worker.config.runtime.clone(),
                &CancelToken::new(),
            )
            .unwrap()
        }

        fn client(&self, inbox: &Arc<Inbox>) -> Client {
            let hub = Hub(Arc::new(Connection(
                self.worker.shared.clone(),
                self.root.clone(),
            )));
            Client::connected(hub, inbox.clone())
        }

        fn install_status_provider(&mut self, plugin: &str) -> Arc<Binding> {
            let record = self.install_plugin(
                plugin,
                Some(&minimal_wasm()),
                &[Capability::MediaSource, Capability::UiStatus],
            );
            let control = self.load_control_sync(&record);
            let binding = self.make_binding(&control);
            let state = self.worker.plugins.get_mut(plugin).unwrap();
            state.runtime = RuntimeSlot::Running(Box::new(RunningRuntime {
                control,
                binding: Some(binding.clone()),
                sources: None,
                init_confirmed: true,
                standby: StandbyState::Active,
            }));
            binding
        }

        fn make_binding(&self, control: &Control) -> Arc<Binding> {
            let lease = self
                .resources
                .ledger
                .reserve(
                    &control.installed().installation_id,
                    &[(Resource::HostBytes, 2 << 20)],
                )
                .unwrap();
            Arc::new(Binding {
                uploads: control.uploads(),
                installed: control.installed().clone(),
                manifest: control.shared_manifest(),
                workbench: control.shared_workbench(),
                activation: self.worker.plugins[&control.installed().plugin_id]
                    .activation
                    .clone(),
                _lease: lease,
            })
        }
    }

    impl Drop for HubRig {
        fn drop(&mut self) {
            for plugin in self.worker.plugins.values_mut() {
                plugin.stop_and_retire(&self.resources.telemetry, &mut self.worker.retiring);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while !self.worker.retiring.is_empty() && Instant::now() < deadline {
                self.worker.retiring.retain(|c| !c.is_quiescent());
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn minimal_wasm() -> Vec<u8> {
        wat::parse_str(
            r#"(module
                (memory (export "memory") 1 4)
                (func (export "iris_abi_version") (result i32) i32.const 2)
                (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
                (func (export "iris_dealloc") (param i32 i32))
                (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0)
            )"#,
        )
        .unwrap()
    }

    fn review_github_version(rig: &mut HubRig, version: &str) -> Installed {
        let manifest = serde_json::json!({
            "id": "vendor.retry", "name": "Retry", "version": version,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2, "abi": 2, "entry": "plugin.wasm"
        });
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, data) in [
            ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
            ("plugin.wasm", minimal_wasm()),
        ] {
            zip.start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&data).unwrap();
        }
        let source = crate::github::GithubSourceRecord {
            owner: "owner".into(),
            repo: "repo".into(),
            auto_update: true,
            pinned_tag: None,
            published_after_archive: None,
            release_tag: Some(format!("v{version}")),
            archive_sha256: Some("a".repeat(64)),
        };
        let installer = &mut rig.worker.config.installer;
        let review = Review::from_github(
            zip.finish().unwrap().into_inner(),
            source,
            installer,
            &rig.resources,
            &CancelToken::new(),
        )
        .unwrap();
        let keep = review.previous().is_some();
        let record = review
            .approve_with_cleanup(installer, BTreeSet::new(), keep, |_| {
                panic!("unexpected purge")
            })
            .unwrap();
        let meta = installer.read_package_meta(&record, None);
        rig.worker.apply_installed_record(&record, meta, true);
        record
    }

    #[test]
    fn late_policy_result_never_replaces_rolled_back_bytes_or_newer_preferences() {
        let mut rig = HubRig::new("late-policy");
        let window = Id(1);
        rig.open_window(window, Generation::default());
        let good = review_github_version(&mut rig, "1.0.0");
        let pending = review_github_version(&mut rig, "2.0.0");
        let id = good.plugin_id.as_str();
        let installer = rig.worker.config.installer.clone();
        let late = installer
            .update_github_policy(&pending, false, false)
            .unwrap();
        rig.worker
            .handle_init_failure(id, InitFailureCause::WasmFault(ErrorCode::Timeout));
        let restored = installer.record(id).unwrap().unwrap();
        assert_eq!(restored.digest, good.digest);
        assert!(!restored.github.as_ref().unwrap().auto_update);
        rig.worker
            .on_github_policy_updated(window, id, Ok(late.clone()));
        let active = rig.worker.plugins[id].record.as_ref().unwrap();
        assert_eq!(active, &restored);
        assert_eq!(installer.load(active).unwrap().manifest.version, "1.0.0");
        let latest = installer
            .update_github_policy(&restored, true, false)
            .unwrap();
        rig.worker
            .on_github_policy_updated(window, id, Ok(latest.clone()));
        rig.worker.on_github_policy_updated(window, id, Ok(late));
        assert_eq!(rig.worker.plugins[id].record.as_ref().unwrap(), &latest);
    }

    #[test]
    fn scan_started_before_retry_cannot_replace_the_retried_installation() {
        let mut rig = HubRig::new("late-scan");
        let window = Id(1);
        rig.open_window(window, Generation::default());
        review_github_version(&mut rig, "1.0.0");
        let pending = review_github_version(&mut rig, "2.0.0");
        let id = pending.plugin_id.as_str();
        rig.worker
            .handle_init_failure(id, InitFailureCause::WasmFault(ErrorCode::Timeout));
        let reviewed = review_github_version(&mut rig, "2.0.0");
        assert_eq!(reviewed.digest, pending.digest);
        let installer = rig.worker.config.installer.clone();
        assert!(rig.worker.plugins[id].fault.is_suspended());
        let scan = || {
            Work::Scanned(Ok(crate::official::BootstrapScan {
                entries: installer.entries().unwrap(),
                pending_reviews: Vec::new(),
            }))
        };
        rig.worker.scan_state.mark_started();
        let late = scan();
        rig.worker.command(crate::hub::Command::RetrySuspended {
            window,
            plugin: id.to_owned(),
        });
        rig.worker.completed(late);
        assert!(rig.worker.scan_state.should_start());
        rig.worker.scan_state.mark_started();
        rig.worker.completed(scan());
        let plugin = &rig.worker.plugins[id];
        assert!(!plugin.fault.is_suspended());
        assert!(plugin.windows.want.contains(&window));
        let active = plugin.record.as_ref().unwrap();
        assert_eq!(active, &reviewed);
        assert_eq!(installer.load(active).unwrap().digest, pending.digest);
        assert_eq!(rig.worker.scan_state, ScanState::Idle);
    }

    #[test]
    fn applying_a_reviewed_suspended_build_preserves_fault_until_retry() {
        let mut rig = HubRig::new("apply-suspended");
        let id = "vendor.suspended";
        let rec = rig.install_plugin(id, Some(&minimal_wasm()), &[]);
        let installer = &rig.worker.config.installer;
        let meta = installer.read_package_meta(&rec, None).unwrap();
        rig.worker
            .fault_store
            .record_init_failure(
                &rec.installation_id,
                Some(&meta.manifest.version),
                rec.digest,
                InitFailureCause::WasmFault(ErrorCode::Timeout),
                true,
            )
            .unwrap();
        assert!(rig.worker.apply_installed_record(&rec, Some(meta), false));
        assert!(rig.worker.plugins[id].fault.is_suspended());
        assert!(!rig.worker.plugins[id].restart);
        rig.worker.publish();
        assert_eq!(
            rig.worker.last_published.plugins[0].status,
            PluginStatus::FaultSuspended
        );
    }

    #[test]
    fn catalog_publish_derives_loading_declarative_and_reaped_states_without_drift() {
        let mut rig = HubRig::new("a2-drift");
        rig.open_window(Id(1), Generation::default());
        let wasm = minimal_wasm();
        let _w = rig.install_plugin("vendor.wasm", Some(&wasm), &[]);
        let decl = rig.install_plugin("vendor.decl", None, &[]);

        // 1. start_load must publish (Loading, Loading) immediately (never Loading + Dormant).
        rig.worker.start_load("vendor.wasm");
        rig.worker.publish();
        let cat = rig.worker.last_published.clone();
        let w_info = cat.plugins.iter().find(|p| p.id == "vendor.wasm").unwrap();
        assert_eq!(w_info.status, PluginStatus::Loading);
        assert_eq!(w_info.runtime_state, RuntimeState::Loading);

        // 2. Declarative plugin with stopped Control must NOT report DeclarativeApplied,
        //    and publish() must reap a quiescent stopped control before deriving states.
        let mut decl_control = rig.load_control_sync(&decl);
        let decl_binding = rig.make_binding(&decl_control);
        let request = CancelToken::default();
        decl_binding.link_request(&request).unwrap();
        decl_control.stop();
        assert!(decl_control.is_quiescent());
        {
            let p = rig.worker.plugins.get_mut("vendor.decl").unwrap();
            p.runtime = RuntimeSlot::Running(Box::new(RunningRuntime {
                control: decl_control,
                binding: Some(decl_binding.clone()),
                sources: None,
                init_confirmed: true,
                standby: StandbyState::Active,
            }));
            // Directly verify derive_states on a stopped declarative control before reap.
            let (_st, rt) = p.derive_states(RuntimeDependency::default());
            assert_ne!(rt, RuntimeState::DeclarativeApplied);
            assert_eq!(rt, RuntimeState::Dormant);
        }
        rig.worker.dirty = true;
        rig.worker.publish();
        assert!(
            rig.worker.plugins["vendor.decl"].is_idle(),
            "publish() must reap quiescent stopped control before deriving states"
        );
        assert!(!decl_binding.is_live());
        assert!(request.is_cancelled());
        let late = CancelToken::default();
        assert_eq!(
            decl_binding.link_request(&late),
            Err(ErrorCode::StaleHandle)
        );
        assert!(late.is_cancelled());
        let decl_info = rig
            .worker
            .last_published
            .plugins
            .iter()
            .find(|p| p.id == "vendor.decl")
            .unwrap();
        assert_eq!(decl_info.status, PluginStatus::Dormant);
        assert_eq!(decl_info.runtime_state, RuntimeState::Dormant);
    }

    #[test]
    fn worker_send_queues_until_init_confirmed_and_reload_preserves_retryable_faults() {
        let mut rig = HubRig::new("a5-a6");
        let win = rig.open_window(Id(1), Generation::default());
        let wasm = minimal_wasm();
        let rec = rig.install_plugin("vendor.gate", Some(&wasm), &[Capability::ReadState]);

        // Put a Running control with init_confirmed == false and window attached (simulating PendingFirstUse init).
        let control = rig.load_control_sync(&rec);
        let binding = rig.make_binding(&control);
        let deadline = Instant::now() + Duration::from_secs(3);
        while control.status() != Status::Ready && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(control.status(), Status::Ready);
        {
            let p = rig.worker.plugins.get_mut("vendor.gate").unwrap();
            p.runtime = RuntimeSlot::Running(Box::new(RunningRuntime {
                control,
                binding: Some(binding),
                sources: None,
                init_confirmed: false,
                standby: StandbyState::Active,
            }));
            p.windows.attached.insert(Id(1));
        }

        // A.5: Command::Send with wake_if_dormant while init_confirmed == false MUST queue in pending_sends.
        rig.worker.command(Command::Send {
            queue_revision: 0,
            window: Id(1),
            plugin: "vendor.gate".into(),
            event: Arc::new(HostEvent::Command {
                id: "run".into(),
                snapshot: None,
            }),
            generation: Generation::default(),
            request: None,
            origin: crate::hub::EventOrigin::Ordinary {
                user_initiated: true,
            },
            wake_if_dormant: true,
            attachment: None,
        });
        assert_eq!(
            rig.worker.plugins["vendor.gate"]
                .windows
                .pending_sends
                .len(),
            1,
            "Worker::send must queue events in pending_sends while init_confirmed is false"
        );

        // A.13d: RetrySuspended on a healthy plugin (not suspended/auto-paused) emits BadState.
        rig.worker.command(Command::RetrySuspended {
            window: Id(1),
            plugin: "vendor.gate".into(),
        });
        let saw_bad_state = win.lock().notices.iter().any(|n| {
            matches!(
                n,
                Notice::Error {
                    plugin: Some(p),
                    code: ErrorCode::BadState,
                    ..
                } if p == "vendor.gate"
            )
        });
        assert!(saw_bad_state);

        // A.6: Command::Reload must preserve InitRetryable and RuntimeAutoPaused (never brick to Hard).
        rig.worker.plugins.get_mut("vendor.gate").unwrap().fault = FaultState::Failed {
            code: ErrorCode::Internal,
            kind: FailureKind::RuntimeAutoPaused,
        };
        rig.worker.command(Command::Reload { disabled: None });
        assert_eq!(
            rig.worker.plugins["vendor.gate"].fault,
            FaultState::Failed {
                code: ErrorCode::Internal,
                kind: FailureKind::RuntimeAutoPaused,
            }
        );
        rig.worker.plugins.get_mut("vendor.gate").unwrap().fault = FaultState::Failed {
            code: ErrorCode::IoError,
            kind: FailureKind::InitRetryable,
        };
        rig.worker.command(Command::Reload { disabled: None });
        assert_eq!(
            rig.worker.plugins["vendor.gate"].fault,
            FaultState::Failed {
                code: ErrorCode::IoError,
                kind: FailureKind::InitRetryable,
            }
        );
    }

    #[test]
    fn late_playback_events_cannot_replace_the_snapshot_for_the_next_attachment() {
        let mut rig = HubRig::new("late-snapshot");
        let window = Id(1);
        let current = Generation {
            media: Id(8),
            seek: Id(3),
            ..Default::default()
        };
        let stale = Generation {
            seek: Id(2),
            ..current
        };
        let inbox = rig.open_window(window, current);
        let client = rig.client(&inbox);
        let changed = |generation, position| HostEvent::StateChanged {
            generation,
            snapshot: PlaybackSnapshot {
                position,
                duration: 120.,
                ..Default::default()
            },
        };
        let shared = rig.worker.shared.clone();
        let mut publish = |event, listeners: &[(&str, bool)]| {
            client.broadcast(event, listeners, |_, result| result.unwrap());
            let batch = std::mem::take(&mut shared.gate.lock().unwrap().commands);
            let mut payload = None;
            for command in batch {
                if let Command::Send { event, .. } = &command
                    && let Some(first) = payload.replace(Arc::as_ptr(event))
                {
                    assert_eq!(first, Arc::as_ptr(event));
                }
                rig.worker.command(command);
            }
            rig.worker.windows[&window]
                .snapshot
                .as_ref()
                .unwrap()
                .position
        };
        let both = &[("vendor.first", false), ("vendor.second", false)];
        assert_eq!(publish(changed(current, 37.), &[]), 37.);
        assert_eq!(publish(changed(stale, 9.), &[]), 37.);
        assert_eq!(publish(changed(current, 42.), both), 42.);
        for event in [
            changed(stale, 9.),
            HostEvent::Tick {
                generation: stale,
                position: 4.,
                duration: 120.,
                paused: false,
            },
            HostEvent::Seeked {
                generation: stale,
                position: 3.,
            },
        ] {
            assert_eq!(publish(event, both), 42.);
        }
        assert_eq!(
            publish(
                HostEvent::Seeked {
                    generation: current,
                    position: 57.
                },
                both
            ),
            57.
        );
    }

    #[test]
    fn region_sync_replaces_a_cleared_chapter_list_before_replay() {
        let mut rig = HubRig::new("cleared-chapters");
        let window = Id(1);
        rig.open_window(window, Generation::default());
        let chapter = iris_api::v2::enhance::Chapter {
            start_ms: 0.into(),
            title: "Old marker".into(),
        };
        for chapters in [vec![chapter], Vec::new()] {
            rig.worker.command(Command::SyncChapters {
                window,
                generation: Generation::default(),
                duration: 120.,
                chapters: chapters.clone(),
            });
            let snapshot = rig.worker.windows[&window].snapshot.as_ref().unwrap();
            assert_eq!(snapshot.duration, 120.);
            assert_eq!(snapshot.chapters, chapters);
        }
        rig.worker.command(Command::SyncChapters {
            window,
            generation: Generation {
                media: Id(42),
                ..Default::default()
            },
            duration: 1.,
            chapters: Vec::new(),
        });
        assert_eq!(
            rig.worker.windows[&window]
                .snapshot
                .as_ref()
                .unwrap()
                .duration,
            120.
        );
    }

    #[test]
    fn standby_missed_windows_replays_to_all_attached_windows_and_stop_retire_clears_loading() {
        let mut rig = HubRig::new("a7-a8");
        let _w1 = rig.open_window(Id(1), Generation::default());
        let _w2 = rig.open_window(Id(2), Generation::default());
        let wasm = minimal_wasm();
        let rec = rig.install_plugin("vendor.sb", Some(&wasm), &[Capability::ReadState]);

        // A.7: Standby tracks per-window missed_windows and replays to all attached windows on wake.
        let mut sb = StandbyState::Active;
        assert!(sb.enter(&rig.resources.telemetry));
        sb.mark_missed_snapshot(Id(1));
        sb.mark_missed_snapshot(Id(2));
        sb.remove_window(Id(2));
        sb.mark_missed_snapshot(Id(2));
        let (was_standby, missed) = sb.leave(&rig.resources.telemetry);
        assert!(was_standby);
        assert_eq!(missed, BTreeSet::from([Id(1), Id(2)]));

        // A.8: stop_and_retire transitions RuntimeSlot::Loading -> Idle, and late Work::Loaded
        //      retires Control without installing into Running and marks dirty.
        {
            let p = rig.worker.plugins.get_mut("vendor.sb").unwrap();
            let cancel = p.activation.0.clone();
            p.runtime = RuntimeSlot::Loading {
                cancel: cancel.clone(),
            };
            p.stop_and_retire(&rig.resources.telemetry, &mut rig.worker.retiring);
            assert!(p.is_idle());
            assert!(cancel.is_cancelled());
        }
        // Late completion for a cancelled load must retire control and mark dirty.
        let late_cancel = CancelToken::new();
        late_cancel.cancel();
        rig.worker.plugins.get_mut("vendor.sb").unwrap().runtime = RuntimeSlot::Loading {
            cancel: late_cancel.clone(),
        };
        rig.worker.dirty = false;
        let control = rig.load_control_sync(&rec);
        rig.worker.completed(Work::Loaded {
            plugin: "vendor.sb".into(),
            cancel: late_cancel,
            result: Ok(Box::new(control)),
        });
        assert!(
            rig.worker.plugins["vendor.sb"].is_idle(),
            "cancelled Work::Loaded must never install stopped Control into Running"
        );
        assert!(rig.worker.dirty);
    }

    #[test]
    fn rejected_modal_send_preserves_its_submission_in_the_error_notice() {
        let mut rig = HubRig::new("rejected-modal-send");
        let generation = Generation::default();
        let inbox = rig.open_window(Id(1), generation);
        let submission = Arc::new(());
        rig.worker.command(Command::Send {
            queue_revision: 0,
            window: Id(1),
            plugin: "vendor.absent".into(),
            event: Arc::new(HostEvent::ModalSubmit {
                id: "connect".into(),
                values: Default::default(),
                action: None,
            }),
            generation,
            request: None,
            origin: crate::hub::EventOrigin::Interaction {
                binding: std::sync::Weak::new(),
                submission: Some(Arc::downgrade(&submission)),
                user_initiated: true,
            },
            wake_if_dormant: true,
            attachment: None,
        });
        assert!(matches!(inbox.lock().notices.pop_front(),
            Some(Notice::ModalError { submission: owner, code: ErrorCode::StaleHandle, .. })
                if owner.ptr_eq(&Arc::downgrade(&submission))));
        assert!(inbox.lock().notices.is_empty());
    }

    #[test]
    fn rejected_source_send_releases_its_ticket_before_plugin_cleanup() {
        let mut rig = HubRig::new("rejected-source-send");
        let generation = Generation::default();
        let inbox = rig.open_window(Id(1), generation);
        let owner = "source-installation";
        let url = "https://example.org/video";
        let ticket = inbox
            .lock()
            .requests
            .issue(
                owner,
                generation.context,
                crate::requests::RequestTarget::Url { url: url.into() },
            )
            .unwrap();
        let request_id = ticket.id;
        // The provider disappeared between ticket allocation and dispatch.
        rig.worker.command(Command::Send {
            queue_revision: 0,
            window: Id(1),
            plugin: "vendor.source".into(),
            event: Arc::new(HostEvent::ResolveUrl {
                request_id,
                url: url.into(),
            }),
            generation,
            request: Some(ticket),
            origin: crate::hub::EventOrigin::Ordinary {
                user_initiated: false,
            },
            wake_if_dormant: true,
            attachment: None,
        });
        assert!(matches!(inbox.lock().notices.pop_front(),
            Some(Notice::Error { request: Some(id), code: ErrorCode::StaleHandle, .. }) if id == request_id));
        assert_eq!(rig.resources.ledger.used(Some(owner), Resource::Handle), 0);
        rig.worker
            .fail_plugin_requests("vendor.source", owner, ErrorCode::Cancelled);
        assert!(inbox.lock().notices.is_empty());
    }

    #[test]
    fn disabling_a_plugin_before_dispatch_reports_only_one_cancellation() {
        let mut rig = HubRig::new("disabled-before-send");
        let generation = Generation::default();
        let inbox = rig.open_window(Id(1), generation);
        let plugin = "vendor.source";
        let record = rig.install_plugin(plugin, Some(&minimal_wasm()), &[Capability::MediaSource]);
        let owner = &record.installation_id;
        let handles = rig.resources.ledger.used(Some(owner), Resource::Handle);
        let ticket = inbox
            .lock()
            .requests
            .issue(
                owner,
                generation.context,
                crate::requests::RequestTarget::Url {
                    url: "https://example.org/video".into(),
                },
            )
            .unwrap();
        let request_id = ticket.id;
        rig.worker.command(Command::Enabled {
            plugin: plugin.into(),
            enabled: false,
        });
        assert!(matches!(inbox.lock().notices.pop_front(),
            Some(Notice::Error { request: Some(id), code: ErrorCode::Cancelled, .. }) if id == request_id));
        rig.worker.fail_pending_request(
            Id(1),
            plugin,
            Some(ticket),
            None,
            ErrorCode::Backpressure,
            true,
        );
        assert!(inbox.lock().notices.is_empty());
        assert_eq!(
            rig.resources.ledger.used(Some(owner), Resource::Handle),
            handles
        );
    }

    #[test]
    fn cleanup_deduplicates_unread_origin_errors_only_for_the_same_plugin() {
        let mut rig = HubRig::new("origin-error-owner");
        let generation = Generation::default();
        let window = Id(1);
        let inbox = rig.open_window(window, generation);
        let owner = "source-installation";
        let plugin = "vendor.source";
        let issue = || {
            inbox
                .lock()
                .requests
                .issue(
                    owner,
                    generation.context,
                    crate::requests::RequestTarget::Url {
                        url: "https://example.org/video".into(),
                    },
                )
                .unwrap()
                .id
        };
        let collision = issue();
        let reported = issue();
        // Origin review can report the source ID before the guest can
        // finish its source request in response to OriginGranted.
        for (provider, request) in [("vendor.other", collision), (plugin, reported)] {
            rig.worker.error(
                window,
                Some(provider.into()),
                Some(request),
                ErrorCode::IoError,
                None,
            );
        }
        rig.worker
            .fail_plugin_requests(plugin, owner, ErrorCode::Cancelled);

        let state = inbox.lock();
        assert_eq!(state.notices.len(), 3);
        assert!(matches!(state.notices.back(),
            Some(Notice::Error { plugin: Some(provider), request: Some(request), code: ErrorCode::Cancelled, .. })
                if provider == plugin && *request == collision));
    }

    #[test]
    fn plugin_failure_reports_the_rejected_playlist_selection_but_not_a_cancelled_send() {
        let mut rig = HubRig::new("invalid-playlist-selection");
        let generation = Generation::default();
        let inbox = rig.open_window(Id(1), generation);
        let owner = "source-installation";
        let target = crate::requests::RequestTarget::Resolve {
            source: "feed".into(),
            entry: "a".into(),
            variant: None,
            next_media: false,
        };
        let mut state = inbox.lock();
        // A queued send still holds its ticket after the user cancelled it.
        let cancelled = state
            .requests
            .issue(owner, generation.context, target.clone())
            .unwrap();
        assert!(state.requests.cancel_request(owner, cancelled.id).unwrap());
        let request = state
            .requests
            .issue(owner, generation.context, target)
            .unwrap()
            .id;
        let media = serde_json::from_value(serde_json::json!({
            "stream":{"source":{"mode":"direct_http","primary":{"url":"https://example.org/audio"}}},
            "playlist":[{"source_id":"feed","entry_id":"b","title":"B"}],
            "playlist_index":0
        })).unwrap();
        assert_eq!(crate::validation::playlist_selection(&media, None), Ok(()));
        let error = ErrorCode::InvalidArgument;
        assert_eq!(
            state
                .requests
                .take_playback(owner, request, generation.context, &media)
                .err(),
            Some(error)
        );
        drop(state);

        rig.worker
            .fail_plugin_requests("vendor.source", owner, error);
        assert!(matches!(inbox.lock().notices.pop_front(),
            Some(Notice::Error { request: Some(id), code: ErrorCode::InvalidArgument, .. }) if id == request));
        rig.worker.fail_pending_request(
            Id(1),
            "vendor.source",
            Some(cancelled),
            None,
            ErrorCode::Backpressure,
            true,
        );
        assert!(inbox.lock().notices.is_empty());
        assert_eq!(rig.resources.ledger.used(Some(owner), Resource::Handle), 0);
    }

    #[test]
    fn playback_failure_and_plugin_cleanup_finish_each_preparing_ticket_only_once() {
        let mut rig = HubRig::new("playback-completion");
        let generation = Generation::default();
        let inbox = rig.open_window(Id(1), generation);
        let plugin = "vendor.source";
        let record = rig.install_plugin(plugin, Some(&minimal_wasm()), &[Capability::MediaSource]);
        let control = rig.load_control_sync(&record);
        let binding = rig.make_binding(&control);
        let owner = &record.installation_id;
        let handles = rig.resources.ledger.used(Some(owner), Resource::Handle);
        let prepare = || {
            let media = serde_json::from_value(serde_json::json!({
                "stream":{"source":{"mode":"direct_http","primary":{"url":"https://example.org/audio"}}}
            })).unwrap();
            let mut state = inbox.lock();
            let request = state
                .requests
                .issue(
                    owner,
                    generation.context,
                    crate::requests::RequestTarget::Url {
                        url: "https://example.org/audio".into(),
                    },
                )
                .unwrap()
                .id;
            state
                .requests
                .take_playback(owner, request, generation.context, &media)
                .unwrap()
        };
        let failed = prepare();
        let cancelled = prepare();
        let disabled = prepare();
        let finish =
            |ticket| inbox.finish_playback(&binding, generation, ticket, Err(ErrorCode::IoError));

        // The UI can drain an error before the worker drops its last Arc.
        finish(&failed).unwrap();
        assert!(matches!(inbox.lock().notices.pop_front(),
            Some(Notice::Error { request: Some(id), code: ErrorCode::IoError, .. }) if id == failed.id));
        assert!(
            inbox
                .lock()
                .requests
                .cancel_request(owner, cancelled.id)
                .unwrap()
        );
        finish(&cancelled).unwrap();
        rig.worker
            .fail_plugin_requests(plugin, owner, ErrorCode::Cancelled);
        finish(&disabled).unwrap();
        assert!(matches!(inbox.lock().notices.pop_front(),
            Some(Notice::Error { request: Some(id), code: ErrorCode::Cancelled, .. }) if id == disabled.id));
        assert!(inbox.lock().notices.is_empty());
        drop((failed, cancelled, disabled));
        assert_eq!(
            rig.resources.ledger.used(Some(owner), Resource::Handle),
            handles
        );
    }

    fn feed_target() -> BrowseTarget {
        BrowseTarget {
            source: "feed".into(),
            folder: None,
            query: None,
            filters: Default::default(),
        }
    }

    fn queue_feed_page(inbox: &Inbox, binding: &Arc<Binding>) -> (Id, Arc<RequestTicket>) {
        let owner = &binding.installed.installation_id;
        let mut state = inbox.lock();
        let generation = state.generation;
        let (view, ticket) = state
            .requests
            .open_view(owner, generation.context, feed_target())
            .unwrap();
        let page = state
            .requests
            .accept_page(
                owner,
                ticket.id,
                generation.context,
                serde_json::from_str(r#"{"source_id":"feed","title":"Feed"}"#).unwrap(),
            )
            .unwrap();
        state.notices.push_back(Notice::Page {
            binding: binding.clone(),
            generation,
            request: ticket.id,
            page: Arc::new(page),
        });
        (view, ticket)
    }

    #[test]
    fn page_commit_requires_inbox_room_and_live_ownership_at_timeout() {
        let mut rig = HubRig::new("page-commit");
        let inbox = rig.open_window(Id(1), Generation::default());
        let client = rig.client(&inbox);
        let plugin = "vendor.feed";
        let binding = rig.install_status_provider(plugin);
        rig.worker.dirty = true;
        rig.worker.publish();

        let catalog = client.catalog();
        let seen = catalog.active_plugin(plugin).unwrap();
        let (view, first) = client.browse(seen, feed_target()).unwrap();
        let reply = |id, next| {
            let mut page: iris_api::v2::source::SourcePage =
                serde_json::from_str(r#"{"source_id":"feed","title":"Feed"}"#).unwrap();
            page.next_page = next;
            crate::actor::Update::test_command(
                Some(inbox.id),
                iris_api::v2::HostCommand::ProvideSourcePage {
                    request_id: id,
                    page: Box::new(page),
                },
            )
        };
        rig.worker.deliver(plugin, reply(first, Some("p2".into())));
        assert_eq!(client.cancel_request(plugin, first), Ok(false));
        assert!(
            matches!(client.poll().as_slice(), [Notice::Page { request, .. }] if *request == first)
        );

        let next = client.next_page(seen, view, "p2").unwrap();
        for i in 0..super::super::INBOX_NORMAL_LIMIT {
            inbox.push(Notice::OriginClosed(Id(i as u64))).unwrap();
        }
        rig.worker.deliver(plugin, reply(next, None));
        assert!(matches!(client.poll().last(), Some(Notice::Error {
            request: Some(id), code: ErrorCode::Backpressure, ..
        }) if *id == next));
        let retry = client.next_page(seen, view, "p2").unwrap();
        rig.worker.deliver(plugin, reply(retry, None));
        assert_eq!(client.cancel_request(plugin, retry), Ok(false));
        client.close_view(plugin, view).unwrap();
        assert_ne!(client.cancel_request(plugin, retry), Ok(false));
        assert!(client.poll().is_empty());

        let (_, unread) = queue_feed_page(&inbox, &binding);
        binding.activation.0.cancel();
        assert_ne!(client.cancel_request(plugin, unread.id), Ok(false));
        assert!(matches!(
            client.poll().as_slice(),
            [Notice::Error {
                code: ErrorCode::Cancelled,
                ..
            }]
        ));
    }

    fn assert_reply_during_window_close(target: Option<Id>) {
        let mut rig = HubRig::new("late-window-reply");
        let closing = rig.open_window(Id(1), Generation::default());
        let sibling = rig.open_window(Id(2), Generation::default());
        let plugin = "vendor.late";
        let binding = rig.install_status_provider(plugin);
        let state = rig.worker.plugins.get_mut(plugin).unwrap();
        state.windows.attached.extend([closing.id, sibling.id]);
        let (_, ticket) = queue_feed_page(&sibling, &binding);

        // Close on the client after the worker's close sweep and before it
        // forwards an actor reply. No sleeps or worker scheduling required.
        let client = rig.client(&closing);
        client.shutdown();
        assert!(closing.is_closed() && rig.worker.windows.contains_key(&closing.id));
        let status = iris_api::v2::HostCommand::SetStatuses { badges: vec![] };
        rig.worker
            .deliver(plugin, crate::actor::Update::test_command(target, status));
        assert_eq!(rig.worker.plugins[plugin].fault, FaultState::Clear);
        assert!(binding.is_live() && !ticket.cancel.is_cancelled());
        let state = sibling.lock();
        assert!(
            matches!(state.notices.front(), Some(Notice::Page { request, .. }) if *request == ticket.id)
        );
        assert_eq!(state.notices.len(), 1 + usize::from(target.is_none()));
    }

    #[test]
    fn closing_window_does_not_revoke_sibling_on_direct_reply() {
        assert_reply_during_window_close(Some(Id(1)));
    }

    #[test]
    fn closing_window_does_not_revoke_sibling_on_global_reply() {
        assert_reply_during_window_close(None);
    }

    #[test]
    fn source_requests_recheck_package_before_and_during_deferred_attachment() {
        let mut rig = HubRig::new("deferred-package");
        let inbox = rig.open_window(Id(1), Generation::default());
        let client = rig.client(&inbox);
        let plugin = "vendor.feed";
        let binding = rig.install_status_provider(plugin);
        rig.worker.dirty = true;
        rig.worker.publish();
        let resolve = |seen| client.resolve(seen, "feed", None, "toyplane", None, false);
        let catalog = client.catalog();
        let seen = catalog.active_plugin(plugin).unwrap();
        let mut replaced = binding.installed.clone();
        replaced.digest[0] ^= 1;
        let stale = PluginInfo {
            installed: Some(replaced.clone()),
            binding: None,
            ..seen.clone()
        };
        assert_eq!(resolve(&stale), Err(ErrorCode::StaleHandle));
        let (view, first) = client.browse(seen, feed_target()).unwrap();
        let second = resolve(seen).unwrap();
        let shared = rig.worker.shared.clone();
        let next = || shared.gate.lock().unwrap().commands.pop_front().unwrap();
        rig.worker.command(next());
        assert_eq!(rig.worker.plugins[plugin].windows.pending_sends.len(), 1);
        rig.worker.plugins.get_mut(plugin).unwrap().record = Ok(replaced);
        rig.worker.command(next());
        rig.worker.drain_pending_sends(plugin);
        assert!(rig.worker.plugins[plugin].windows.pending_sends.is_empty());
        let failed: Vec<_> = client
            .poll()
            .into_iter()
            .map(|notice| match notice {
                Notice::Error {
                    request: Some(id),
                    code: ErrorCode::StaleHandle,
                    ..
                } => id,
                _ => panic!("unexpected notice"),
            })
            .collect();
        assert_eq!(failed, [second, first]);
        let owner = &binding.installed.installation_id;
        let state = inbox.lock();
        assert_eq!(state.requests.in_flight_count(owner), 0);
        // A failed first page has no cursor and no owner left to close it.
        assert_eq!(
            state.requests.target(owner, view).err(),
            Some(ErrorCode::StaleHandle)
        );
    }

    #[test]
    fn source_actions_remain_bound_before_and_after_entering_the_attachment_queue() {
        let mut rig = HubRig::new("source-action-owner");
        let inbox = rig.open_window(Id(1), Generation::default());
        let plugin = "vendor.actions";
        let original = rig.install_status_provider(plugin);
        rig.worker.dirty = true;
        rig.worker.publish();
        let session = crate::WindowSession::new(rig.client(&inbox), None);
        let action = || HostEvent::SourceEntryAction {
            source_id: "feed".into(),
            folder_id: Some("season".into()),
            entry_id: "episode".into(),
            action_id: "save".into(),
        };
        let shared = rig.worker.shared.clone();
        let enqueue = |user| {
            let report = if user {
                session.send_user_event(plugin, action())
            } else {
                session.send_to(plugin, action())
            };
            assert!(report.notices.is_empty());
            let command = shared.gate.lock().unwrap().commands.pop_front().unwrap();
            let Command::Send { origin, .. } = &command else {
                panic!("expected source action")
            };
            assert!(matches!(origin, crate::hub::EventOrigin::Interaction {
                submission: None, user_initiated, ..
            } if *user_initiated == user));
            assert!(origin.accepts_binding(Some(&original)));
            command
        };
        rig.worker.command(enqueue(true));
        let delayed = enqueue(false);
        assert_eq!(rig.worker.plugins[plugin].windows.pending_sends.len(), 1);
        // Even an identical package restarted under the same installation
        // must never receive an action from its predecessor.
        let replacement = rig.make_binding(rig.worker.plugins[plugin].control().unwrap());
        rig.worker
            .plugins
            .get_mut(plugin)
            .unwrap()
            .running_mut()
            .unwrap()
            .binding = Some(replacement.clone());
        rig.worker.command(delayed);
        let pending = &rig.worker.plugins[plugin].windows.pending_sends;
        assert_eq!(pending.len(), 1);
        assert!(!pending[0].origin.accepts_binding(Some(&replacement)));
        original.activation.0.cancel();
        assert!(matches!(
            session.send_user_event(plugin, action()).notices.as_slice(),
            [Notice::Error {
                code: ErrorCode::StaleHandle,
                ..
            }]
        ));
        assert!(shared.gate.lock().unwrap().commands.is_empty());
    }

    #[test]
    fn global_replay_waits_for_room_before_marking_window_ready() {
        let mut rig = HubRig::new("full-replay");
        let (inbox, mut wake) = rig.open_window_with_wake(Id(3), Generation::default());
        let client = rig.client(&inbox);
        let plugin = "vendor.replay";
        let binding = rig.install_status_provider(plugin);
        let owner = &binding.installed.installation_id;
        for _ in 0..2 {
            let status = iris_api::v2::HostCommand::SetStatuses { badges: vec![] };
            rig.worker
                .deliver(plugin, crate::actor::Update::test_command(None, status));
        }

        let capacity = super::super::INBOX_NORMAL_LIMIT;
        for i in 1..capacity {
            inbox.push(Notice::OriginClosed(Id(i as u64))).unwrap();
        }
        // One slot cannot hold both updates. No partial replay, readiness
        // or timer retry until the UI actually consumes a notice.
        rig.worker.shared.gate.lock().unwrap().wake = false;
        assert!(!rig.worker.attach_window(plugin, inbox.id));
        assert!(
            !rig.worker.plugins[plugin]
                .windows
                .attached
                .contains(&inbox.id)
        );
        assert!(inbox.lock().ready.is_empty());
        assert_eq!(inbox.lock().notices.len(), capacity - 1);
        assert!(!rig.worker.shared.gate.lock().unwrap().wake);
        assert!(wake.try_recv().is_ok() && wake.try_recv().is_err());

        assert_eq!(client.poll_bounded(1, usize::MAX).0.len(), 1);
        assert!(rig.worker.shared.gate.lock().unwrap().wake);
        // The previous partial poll has already scheduled a wake. The
        // attachment must be visible even when it coalesces with that wake.
        assert!(!rig.worker.attach_window(plugin, inbox.id));
        assert!(inbox.lock().ready.contains(owner));
        assert!(wake.try_recv().is_ok() && wake.try_recv().is_err());
        let (first, synced) =
            client.poll_bounded(crate::POLL_NOTICE_LIMIT, crate::POLL_ACTION_LIMIT);
        assert_eq!(first.len(), crate::POLL_NOTICE_LIMIT);
        assert!(!synced.contains(owner));
        assert!(wake.try_recv().is_ok() && wake.try_recv().is_err());
        let (rest, synced) = client.poll_bounded(usize::MAX, 1);
        assert!(matches!(rest.last(), Some(Notice::Commands(_))));
        assert!(!synced.contains(owner));
        assert!(wake.try_recv().is_ok() && wake.try_recv().is_err());
        let (last, synced) = client.poll_bounded(usize::MAX, 1);
        assert!(matches!(last.as_slice(), [Notice::Commands(_)]));
        assert!(synced.contains(owner));
        assert_eq!(first.len() + rest.len() + last.len(), capacity);
        assert!(wake.try_recv().is_err());
        client.shutdown();
        assert!(inbox.lock().ready.is_empty());
        assert!(wake.try_recv().is_err());
    }

    #[test]
    fn polling_after_revocation_finishes_unread_source_replies_before_cleanup() {
        let mut rig = HubRig::new("revoked-before-poll");
        let generation = Generation::default();
        let inbox = rig.open_window(Id(1), generation);
        let client = rig.client(&inbox);
        let plugin = "vendor.source";
        let record = rig.install_plugin(plugin, Some(&minimal_wasm()), &[Capability::MediaSource]);
        let control = rig.load_control_sync(&record);
        let binding = rig.make_binding(&control);
        let owner = &record.installation_id;
        let request = queue_feed_page(&inbox, &binding).1.id;
        let (_, retained) = queue_feed_page(&inbox, &binding);
        let (closed, _) = queue_feed_page(&inbox, &binding);
        inbox.lock().requests.close_view(owner, closed).unwrap();

        // stop_with_telemetry revokes the binding before fail_plugin_requests.
        binding.activation.0.cancel();
        let notices = client.poll();
        assert_eq!(notices.len(), 2);
        for (notice, expected) in notices.iter().zip([request, retained.id]) {
            assert!(matches!(notice,
                Notice::Error { request: Some(id), code: ErrorCode::Cancelled, .. } if *id == expected));
        }
        assert!(retained.cancel.is_cancelled());
        rig.worker
            .fail_plugin_requests(plugin, owner, ErrorCode::Cancelled);
        assert!(client.poll().is_empty());
    }

    #[test]
    fn uninstall_finishes_pending_and_unread_source_requests_in_a_sibling_window() {
        let mut rig = HubRig::new("uninstall-requests");
        let generation = Generation::default();
        rig.open_window(Id(1), generation);
        let sibling = rig.open_window(Id(2), generation);
        let id = "vendor.source";
        let record = rig.install_plugin(id, Some(&minimal_wasm()), &[Capability::MediaSource]);
        let control = rig.load_control_sync(&record);
        let binding = rig.make_binding(&control);
        rig.worker.plugins.get_mut(id).unwrap().runtime =
            RuntimeSlot::Running(Box::new(RunningRuntime {
                control,
                binding: Some(binding.clone()),
                sources: None,
                init_confirmed: true,
                standby: StandbyState::Active,
            }));
        let owner = &record.installation_id;
        let browse_id = queue_feed_page(&sibling, &binding).1.id;
        let resolve = sibling
            .lock()
            .requests
            .issue(
                owner,
                generation.context,
                crate::requests::RequestTarget::Resolve {
                    source: "feed".into(),
                    entry: "episode".into(),
                    variant: None,
                    next_media: false,
                },
            )
            .unwrap();
        rig.worker.command(Command::Uninstall {
            window: Id(1),
            plugin: id.into(),
            installation_id: record.installation_id,
            keep_data: false,
        });
        assert!(resolve.cancel.is_cancelled());
        let state = sibling.lock();
        assert_eq!(state.notices.len(), 2);
        for expected in [browse_id, resolve.id] {
            assert!(state.notices.iter().any(|notice| matches!(notice,
                Notice::Error { plugin: Some(plugin), request: Some(request), code: ErrorCode::Cancelled, .. }
                    if plugin == id && *request == expected
            )));
        }
    }

    #[test]
    fn expire_origins_never_aborts_applying_and_uninstall_guards_enabled_and_pending_summaries() {
        let mut rig = HubRig::new("a12-a13");
        let win = rig.open_window(Id(1), Generation::default());
        let wasm = minimal_wasm();
        let mut rec = rig.install_plugin(
            "vendor.org",
            Some(&wasm),
            &[Capability::MediaSource, Capability::NetHttp],
        );

        // A.12: An OriginReview in ReviewPhase::Applying with an expired deadline must NOT be expired.
        let control = rig.load_control_sync(&rec);
        let binding = rig.make_binding(&control);
        let grant = NetworkGrant::new(
            rec.installation_id.clone(),
            BTreeSet::from([Capability::NetHttp]),
            NetworkDeclaration::default(),
            &rig.resources.ledger,
        )
        .unwrap();
        let store = OriginStore::new(
            rig.root.join("state"),
            rec.installation_id.clone(),
            rig.resources.ledger.clone(),
        )
        .unwrap();
        let cancel = iris_base::net::http_client::HttpCancel::default();
        let origin_review = store
            .review(&grant, "http://127.0.0.1:8080", &cancel)
            .unwrap();
        rig.worker.origins.insert_ready(
            Id(900),
            Id(1),
            Duration::from_secs(0),
            OriginReviewMeta {
                binding: binding.clone(),
                generation: Generation::default(),
                request: Id(901),
                receipt_scope: None,
                origin: "http://127.0.0.1:8080".into(),
                network: grant,
                store,
                cancel: cancel.clone(),
            },
            origin_review,
        );
        let _ = rig.worker.origins.begin_applying(Id(900)).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        rig.worker.expire_origins();
        assert!(
            matches!(
                rig.worker.origins.get(&Id(900)).map(|s| &s.phase),
                Some(ReviewPhase::Applying)
            ),
            "expire_origins must never expire a slot in ReviewPhase::Applying"
        );
        assert!(!cancel.is_cancelled());
        rig.worker.origins.remove(Id(900));
        let mut ctrl = control;
        ctrl.stop();
        if !ctrl.is_quiescent() {
            rig.worker.retiring.push(ctrl);
        }

        // A.13a: PendingFirstUse plugin must not write SourceSummaryStore on disk.
        rec.commit_state = UpdateCommitState::PendingFirstUse;
        rig.worker.plugins.get_mut("vendor.org").unwrap().record = Ok(rec.clone());
        let pending_binding = Arc::new(Binding {
            uploads: Default::default(),
            installed: rec.clone(),
            manifest: rig.worker.plugins["vendor.org"].manifest.clone().unwrap(),
            workbench: None,
            activation: Default::default(),
            _lease: rig
                .resources
                .ledger
                .reserve(&rec.installation_id, &[(Resource::HostBytes, 4096)])
                .unwrap(),
        });
        let sample_entry = SourceEntrySummary {
            entry_id: "e1".into(),
            display_name: "Entry".into(),
            icon: None,
        };
        rig.worker
            .publish_source_summaries("vendor.org", &pending_binding, "src", &[sample_entry])
            .unwrap();
        assert!(
            rig.worker
                .summary_store
                .load_for_version(&rec.installation_id, rec.digest)
                .is_empty(),
            "PendingFirstUse plugin must not overwrite disk SourceSummaryStore"
        );

        // A.13c: Work::Scanned removing a plugin must fail pending InboxState.requests.
        let (_view, ticket) = win
            .lock()
            .requests
            .open_view(
                &rec.installation_id,
                Id(0),
                BrowseTarget {
                    source: "src".into(),
                    folder: None,
                    query: None,
                    filters: Default::default(),
                },
            )
            .unwrap();
        let req_id = ticket.id;
        rig.worker.scan_state.mark_started();
        rig.worker
            .completed(Work::Scanned(Ok(crate::official::BootstrapScan {
                entries: Vec::new(),
                pending_reviews: Vec::new(),
            })));
        assert!(ticket.cancel.is_cancelled());
        let saw_cancelled = win.lock().notices.iter().any(|n| {
            matches!(
                n,
                Notice::Error {
                    plugin: Some(p),
                    request: Some(r),
                    code: ErrorCode::Cancelled,
                    ..
                } if p == "vendor.org" && *r == req_id
            )
        });
        assert!(saw_cancelled);

        // A.13e: Command::Enabled(true) must ignore a mid-uninstall plugin.
        let rec2 = rig.install_plugin("vendor.uninst", Some(&wasm), &[]);
        rig.worker.command(Command::Uninstall {
            window: Id(1),
            plugin: "vendor.uninst".into(),
            installation_id: rec2.installation_id.clone(),
            keep_data: false,
        });
        assert!(rig.worker.is_uninstalling("vendor.uninst"));
        rig.worker.command(Command::Enabled {
            plugin: "vendor.uninst".into(),
            enabled: false,
        });
        rig.worker.command(Command::Enabled {
            plugin: "vendor.uninst".into(),
            enabled: true,
        });
        assert!(rig.worker.is_uninstalling("vendor.uninst"));
        assert_eq!(
            rig.worker.plugins["vendor.uninst"].derive_states(RuntimeDependency::default()),
            (PluginStatus::Stopping, RuntimeState::Disabled)
        );
    }
}
