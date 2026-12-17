use super::{
    Binding, Notice, PluginStatus, ReviewSummary, RuntimeState,
    worker::{PendingReview, Plugin, Worker},
};
use crate::{
    diagnostics::DiagnosticSource,
    installation::{
        GithubUpgradeDecision, InitFailureCause, Installed, Installer,
        NORMAL_INIT_FAILURE_THRESHOLD, PackageMetadata, Review, SourceSummaryStore,
        UpdateCommitState,
    },
    instance::{Blob, next_id},
    ledger::{Reservation, Resource},
    runtime::{Control, Resources, Setup},
    storage::Storage,
    subtitle_transfer::ExecutedSubtitleTransfer,
};
use iris_api::v2::{Capability, ErrorCode, HostEvent, Id};
use iris_base::rt::{CancelToken, Deadline};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub(super) type DetailedError = (ErrorCode, Option<String>);
pub(super) type DecisionResult<T> = Result<(T, Option<PackageMetadata>), DetailedError>;

pub(super) struct Completed {
    pub work: Work,
    pub _lease: Reservation,
}
pub(super) enum Work {
    OriginReviewed {
        id: Id,
        result: Result<Box<super::super::network::consent::OriginReview>, ErrorCode>,
    },
    OriginApplied {
        id: Id,
        result: Result<iris_api::v2::task_result::OriginResult, ErrorCode>,
    },
    Scanned(Result<super::super::official::BootstrapScan, ErrorCode>),
    Loaded {
        plugin: String,
        ticket: Id,
        result: Result<Box<Control>, ErrorCode>,
    },
    Reviewed {
        id: Id,
        result: Result<Box<Review>, DetailedError>,
    },
    Installed {
        window: Id,
        id: Id,
        dev_source: Option<PathBuf>,
        result: Result<(Installed, Option<PackageMetadata>), ErrorCode>,
    },
    Uninstalled {
        plugin: String,
        result: Result<(), ErrorCode>,
    },
    SubtitleTransferDone {
        window: Id,
        plugin: String,
        binding: Arc<Binding>,
        outcome: ExecutedSubtitleTransfer,
    },
    GithubUpgraded {
        job_id: Id,
        window: Id,
        manual: bool,
        result: DecisionResult<GithubUpgradeDecision>,
    },
    GithubPolicyUpdated {
        window: Id,
        plugin: String,
        result: Result<Installed, ErrorCode>,
    },
    DevReloaded {
        job_id: Id,
        window: Id,
        plugin: String,
        path: PathBuf,
        result: DecisionResult<crate::installation::DevReloadDecision>,
    },
}
impl Worker {
    pub(crate) fn reserve_job_lease(&self) -> Result<Reservation, ErrorCode> {
        if self.jobs >= 8 {
            return Err(ErrorCode::Backpressure);
        }
        self.shared
            .ledger
            .reserve("host-coordinator", &[(Resource::HostBytes, 2 << 20)])
    }
    pub(crate) fn submit_reserved(
        &mut self,
        compile: bool,
        owner: &str,
        lease: Reservation,
        job: impl FnOnce() -> Work + Send + 'static,
    ) -> Result<(), ErrorCode> {
        let shared = self.shared.clone();
        let pool = if compile {
            &self.load_pool
        } else {
            &self.disk_pool
        };
        pool.submit(
            owner,
            Box::new(move || {
                let work = job();
                let mut gate = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
                gate.completed.push_back(Completed {
                    work,
                    _lease: lease,
                });
                gate.wake = true;
                shared.changed.notify_one();
            }),
        )?;
        self.jobs += 1;
        Ok(())
    }
    pub(crate) fn submit(
        &mut self,
        compile: bool,
        owner: &str,
        job: impl FnOnce() -> Work + Send + 'static,
    ) -> Result<(), ErrorCode> {
        // Completion capacity is reserved at admission. No worker blocks on a
        // UI queue, and cancelled work stays charged until it really exits.
        let lease = self.reserve_job_lease()?;
        self.submit_reserved(compile, owner, lease, job)
    }
    pub(crate) fn start_load(&mut self, id: &str) {
        let Ok(installed) = self.plugins[id].record.clone() else {
            return;
        };
        let Ok(ticket) = super::super::instance::next_id().map(Id) else {
            return;
        };
        let cancel = CancelToken::new();
        let job_cancel = cancel.clone();
        let installer = self.config.installer.clone();
        let setup = self.config.runtime.clone();
        let plugin = id.to_owned();
        if self
            .submit(true, id, move || Work::Loaded {
                plugin,
                ticket,
                result: guarded(|| Control::load(&installer, installed, setup, &job_cancel))
                    .map(Box::new),
            })
            .is_ok()
        {
            let plugin = self.plugins.get_mut(id).unwrap();
            plugin.loading = Some((ticket, cancel));
            plugin.restart = false;
            plugin.status = PluginStatus::Loading;
            self.dirty = true;
        }
    }
    pub(crate) fn attach_window(&mut self, plugin: &str, window: Id) {
        let state = &self.plugins[plugin];
        if state.attached.contains(&window) {
            return;
        }
        let Some(binding) = state.binding.clone().filter(|b| b.is_live()) else {
            return;
        };
        let Some(win_state) = self.active_window(window) else {
            return;
        };
        let inbox = win_state.inbox.clone();
        let generation = win_state.generation;
        let snapshot = win_state.snapshot.clone();
        let browser_inbox = inbox.clone();
        let browser = Arc::new(move |transaction, generation, url: &str| {
            if !binding.is_live() {
                return Err(ErrorCode::Cancelled);
            }
            browser_inbox.push(Notice::Browser {
                binding: binding.clone(),
                generation,
                transaction,
                url: url.into(),
            })
        });
        let Some(state) = self.plugins.get_mut(plugin) else {
            return;
        };
        let Some(control) = &mut state.control else {
            return;
        };
        match control.attach_window(window, generation, snapshot, browser) {
            Ok(()) => {
                state.attached.insert(window);
                let access = control.window_access(window).ok();
                let installation_id = control.installed().installation_id.clone();
                let replay = state.global_updates.clone();
                // Enqueue replayed global UI updates (`SetTheme`, `SetPreset`, etc.) BEFORE
                // publishing `ready`, so any `WindowSession::poll()` observing `ready` is
                // guaranteed to drain all replayed commands in the same poll cycle.
                for commands in replay {
                    let _ = inbox.push(Notice::Commands(commands));
                }
                {
                    let mut inbox_state = inbox.lock();
                    if let Some(access) = access {
                        inbox_state.access.insert(access.owner.clone(), access);
                    }
                    inbox_state.ready.insert(installation_id);
                }
                inbox.notify();
                if !state.pending_sends.is_empty() {
                    self.shared.signal();
                }
            }
            Err(
                ErrorCode::StaleHandle
                | ErrorCode::Cancelled
                | ErrorCode::Backpressure
                | ErrorCode::QuotaExceeded,
            ) => {}
            Err(error) => self.fail_plugin(plugin, error),
        }
    }
    pub(super) fn pump_uninstalls(&mut self) {
        // A scan started before an uninstall must not later resurrect its
        // snapshot. Outstanding load and retiring control jobs can still write.
        if self.scanning || self.uninstalling.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        for (id, pending) in &mut self.uninstalling {
            if self
                .plugins
                .get(id)
                .is_some_and(|p| p.loading.is_some() || p.control.is_some())
                || self.retiring.iter().any(|c| c.installed().plugin_id == *id)
            {
                continue;
            }
            if let Some(record) = pending.record.take() {
                ready.push((record, pending.keep_data));
            }
        }
        for (record, keep_data) in ready {
            let installer = self.config.installer.clone();
            let setup = self.config.runtime.clone();
            let plugin = record.plugin_id.clone();
            if let Err(error) = self.submit(false, "uninstall", move || {
                let result = guarded(|| {
                    installer.uninstall(&record, keep_data, |id| {
                        remove_installation_data(&setup, id)
                    })
                });
                Work::Uninstalled {
                    plugin: record.plugin_id,
                    result,
                }
            }) {
                self.completed(Work::Uninstalled {
                    plugin,
                    result: Err(error),
                });
            }
        }
    }
    pub(crate) fn completed(&mut self, work: Work) {
        match work {
            Work::OriginReviewed { id, result } => self.origin_reviewed(id, result.map(|r| *r)),
            Work::OriginApplied { id, result } => self.origin_applied(id, result),
            Work::Scanned(result) => self.scanned(result),
            Work::Loaded {
                plugin,
                ticket,
                result,
            } => self.loaded(&plugin, ticket, result.map(|control| *control)),
            Work::Reviewed { id, result } => {
                let Some(pending) = self.reviews.get_mut(&id) else {
                    self.review_slots.remove(&id);
                    self.dev_review_sources.remove(&id);
                    return;
                };
                let window = pending.window;
                let active_inbox = self.windows.get(&window).map(|w| w.inbox.clone());
                match result {
                    Ok(review) => {
                        let summary = self
                            .shared
                            .ledger
                            .reserve("host-coordinator", &[(Resource::HostBytes, 2 << 20)])
                            .map(|lease| {
                                Arc::new(ReviewSummary {
                                    id,
                                    manifest: review.manifest().clone(),
                                    digest: review.digest(),
                                    previous: review.previous().cloned(),
                                    archived: review.archived().cloned(),
                                    github: review.github().cloned(),
                                    _lease: lease,
                                })
                            });
                        pending.review = Some(*review);
                        match summary.and_then(|summary| {
                            active_inbox
                                .ok_or(ErrorCode::Cancelled)?
                                .push(Notice::Review(summary))
                        }) {
                            Ok(()) => {}
                            Err(error) => {
                                self.reviews.remove(&id);
                                self.review_slots.remove(&id);
                                self.dev_review_sources.remove(&id);
                                self.error(window, None, Some(id), error, None);
                            }
                        }
                    }
                    Err((error, message)) => {
                        self.reviews.remove(&id);
                        self.review_slots.remove(&id);
                        self.dev_review_sources.remove(&id);
                        self.error(window, None, Some(id), error, message);
                    }
                }
            }
            Work::Installed {
                window,
                id,
                dev_source,
                result,
            } => {
                self.review_slots.remove(&id);
                let telemetry = self.config.runtime.resources.telemetry.clone();
                match result {
                    Ok((record, meta)) => {
                        self.set_dev_source(&record.plugin_id, dev_source);
                        let manifest = meta.as_ref().map(|m| m.manifest.clone());
                        let workbench = meta.as_ref().and_then(|m| m.workbench.clone());
                        if let Some(m) = &meta {
                            self.shared.assets.insert(
                                &record.installation_id,
                                record.digest,
                                m.assets.clone(),
                            );
                        }
                        let is_declarative = manifest.as_ref().is_some_and(|m| m.entry.is_none());
                        let summaries = if !record.grants.contains(&Capability::MediaSource) {
                            let _ = SourceSummaryStore::invalidate(
                                &self.config.runtime.state_directory,
                                &record.installation_id,
                            );
                            BTreeMap::new()
                        } else if record.commit_state == UpdateCommitState::PendingFirstUse {
                            // Keep `previous_good`'s digest-pinned summary file intact on disk
                            // until the update is confirmed or rolled back.
                            BTreeMap::new()
                        } else {
                            self.summary_store
                                .load_for_version(&record.installation_id, record.digest)
                        };
                        let mut old_identity = None;
                        if let Some(state) = self.plugins.get_mut(&record.plugin_id) {
                            old_identity = state
                                .record
                                .as_ref()
                                .ok()
                                .map(|r| (r.installation_id.clone(), r.digest));
                            let prev_ui = state.ui_windows.clone();
                            state.stop_with_telemetry(&telemetry);
                            if let Some(control) = state.control.take()
                                && !control.is_quiescent()
                            {
                                self.retiring.push(control);
                            }
                            state.record = Ok(record.clone());
                            state.manifest = manifest;
                            state.workbench = workbench;
                            state.source_summaries = summaries;
                            state.enabled = true;
                            state.failure = None;
                            state.fault_suspended = false;
                            state.consecutive_init_failures = 0;
                            state.last_fault_error = None;
                            state.runtime_auto_paused = false;
                            state.init_retryable = false;
                            state.status = PluginStatus::Dormant;
                            state.runtime_state = RuntimeState::Dormant;
                            state.restart = is_declarative;
                            if !is_declarative && !prev_ui.is_empty() {
                                state.want_windows = prev_ui.clone();
                                state.ui_windows = prev_ui;
                            }
                        } else {
                            self.plugins.insert(
                                record.plugin_id.clone(),
                                Plugin {
                                    record: Ok(record.clone()),
                                    manifest,
                                    workbench,
                                    source_summaries: summaries,
                                    enabled: true,
                                    status: PluginStatus::Dormant,
                                    runtime_state: RuntimeState::Dormant,
                                    failure: None,
                                    fault_suspended: false,
                                    consecutive_init_failures: 0,
                                    last_fault_error: None,
                                    runtime_auto_paused: false,
                                    init_confirmed_in_process: false,
                                    init_retryable: false,
                                    binding: None,
                                    sources: None,
                                    control: None,
                                    loading: None,
                                    restart: is_declarative,
                                    want_windows: BTreeSet::new(),
                                    ui_windows: BTreeSet::new(),
                                    attached: BTreeSet::new(),
                                    pending_sends: VecDeque::new(),
                                    standby_since: None,
                                    standby_counted: false,
                                    standby_missed_snapshot: false,
                                    in_flight_transfers: 0,
                                    global_updates: Vec::new(),
                                },
                            );
                        }
                        if let Some((old_id, old_digest)) = old_identity {
                            if old_id != record.installation_id {
                                self.shared.assets.invalidate_installation(&old_id);
                            } else if old_digest != record.digest {
                                self.shared.assets.invalidate_version(&old_id, old_digest);
                            }
                            self.shared.subtitle_transfers.revoke_installation(&old_id);
                            self.fail_plugin_requests(
                                &record.plugin_id,
                                &old_id,
                                ErrorCode::Cancelled,
                            );
                        }
                        self.config.disabled.remove(&record.plugin_id);
                        self.dirty = true;
                        self.publish();
                        if let Some(window) = self.active_window(window)
                            && let Err(err) = window.inbox.push(Notice::Installed(record))
                        {
                            log::warn!("failed to deliver Installed notice: {err:?}");
                        }
                    }
                    Err(error) => self.error(window, None, Some(id), error, None),
                }
            }
            Work::Uninstalled { plugin, result } => {
                let Some(pending) = self.uninstalling.remove(&plugin) else {
                    return;
                };
                let notice = match result {
                    Ok(()) => {
                        if let Some(removed) = self.plugins.remove(&plugin)
                            && let Ok(rec) = removed.record
                        {
                            self.shared
                                .assets
                                .invalidate_installation(&rec.installation_id);
                            self.shared
                                .subtitle_transfers
                                .revoke_installation(&rec.installation_id);
                        }
                        self.config.disabled.remove(&plugin);
                        self.config.runtime.resources.diagnostics.remove(&plugin);
                        self.set_dev_source(&plugin, None);
                        self.dirty = true;
                        self.publish();
                        Notice::Uninstalled(plugin)
                    }
                    Err(code) => {
                        self.rescan = true;
                        Notice::UninstallFailed {
                            plugin,
                            keep_data: pending.keep_data,
                            code,
                        }
                    }
                };
                if let Some(win) = self
                    .active_window(pending.window)
                    .or_else(|| self.windows.values().next())
                    && let Err(err) = win.inbox.push(notice)
                {
                    log::warn!("failed to deliver uninstall result: {err:?}");
                }
            }
            Work::SubtitleTransferDone {
                window,
                plugin,
                binding,
                outcome,
            } => {
                if let Some(state) = self.plugins.get_mut(&plugin) {
                    state.in_flight_transfers = state.in_flight_transfers.saturating_sub(1);
                }
                if !binding.is_live() || self.active_window(window).is_none() {
                    return;
                }
                let Some(control) = self.plugins.get(&plugin).and_then(|p| p.control.as_ref())
                else {
                    return;
                };
                let (response_blob, attachment, error_code, error_message) = match outcome
                    .response_body
                {
                    Some(bytes) => match next_id().and_then(|raw_id| {
                        Blob::new(
                            &self.shared.ledger,
                            &binding.installed.installation_id,
                            bytes,
                        )
                        .map(|blob| (Id(raw_id), Arc::new(blob)))
                    }) {
                        Ok((blob_id, blob)) => (Some(blob_id), Some((blob_id, blob)), None, None),
                        Err(code) => (None, None, Some(code as i32), Some(format!("{code:?}"))),
                    },
                    None => {
                        let code = outcome.error_code.unwrap_or(ErrorCode::IoError);
                        (None, None, Some(code as i32), Some(format!("{code:?}")))
                    }
                };
                let _ = control.send_with_blob(
                    window,
                    HostEvent::SubtitleTransferCompleted {
                        request_id: outcome.request_id,
                        transfer_id: outcome.transfer_id,
                        status: outcome.status,
                        response_blob,
                        error_code,
                        error_message,
                    },
                    None,
                    false,
                    attachment,
                );
            }
            Work::GithubUpgraded {
                job_id,
                window,
                manual,
                result,
            } => self.on_github_upgraded(job_id, window, manual, result),
            Work::GithubPolicyUpdated {
                window,
                plugin,
                result,
            } => self.on_github_policy_updated(window, &plugin, result),
            Work::DevReloaded {
                job_id,
                window,
                plugin,
                path,
                result,
            } => self.on_dev_reloaded(job_id, window, &plugin, path, result),
        }
    }
    fn scanned(&mut self, result: Result<super::super::official::BootstrapScan, ErrorCode>) {
        self.scanning = false;
        let scan = match result {
            Ok(scan) => scan,
            Err(error) => {
                if let Some(&window_id) = self.windows.keys().next() {
                    self.error(window_id, None, None, error, None);
                }
                return;
            }
        };
        let entries = scan.entries;
        self.config
            .runtime
            .resources
            .telemetry
            .set_discovered_count(entries.len());
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let seen: BTreeSet<_> = entries.iter().map(|e| e.plugin_id.clone()).collect();
        let removed_ids: Vec<_> = self
            .plugins
            .keys()
            .filter(|id| !seen.contains(*id) && !self.uninstalling.contains_key(*id))
            .cloned()
            .collect();
        for id in removed_ids {
            self.set_dev_source(&id, None);
            if let Some(mut plugin) = self.plugins.remove(&id) {
                plugin.stop_with_telemetry(&telemetry);
                if let Ok(rec) = &plugin.record {
                    self.shared
                        .assets
                        .invalidate_installation(&rec.installation_id);
                    self.shared
                        .subtitle_transfers
                        .revoke_installation(&rec.installation_id);
                }
                if let Some(control) = plugin.control.take()
                    && !control.is_quiescent()
                {
                    self.retiring.push(control);
                }
            }
        }
        for entry in entries {
            if self.uninstalling.contains_key(&entry.plugin_id) {
                continue;
            }
            let enabled = !self.config.disabled.contains(&entry.plugin_id);
            // Keep a valid installation record for explicit repair, but never advertise
            // a missing or unverified package as a dormant, activatable plugin.
            let scan_error = entry.record.as_ref().err().copied().or_else(|| {
                entry
                    .manifest
                    .is_none()
                    .then_some(ErrorCode::InvalidArgument)
            });
            let is_declarative = entry.manifest.as_ref().is_some_and(|m| m.entry.is_none());
            if let (Ok(rec), Some(assets)) = (&entry.record, &entry.assets) {
                self.shared
                    .assets
                    .insert(&rec.installation_id, rec.digest, assets.clone());
            }
            let summaries = match &entry.record {
                Ok(rec)
                    if rec.grants.contains(&Capability::MediaSource)
                        && rec.commit_state != UpdateCommitState::PendingFirstUse =>
                {
                    self.summary_store
                        .load_for_version(&rec.installation_id, rec.digest)
                }
                _ => BTreeMap::new(),
            };
            let (fault_suspended, consecutive_init_failures, last_fault_error) = match &entry.record
            {
                Ok(rec) => match self.fault_store.version_state(
                    &rec.installation_id,
                    entry.manifest.as_ref().map(|m| m.version.as_str()),
                    rec.digest,
                ) {
                    Ok(Some(f)) => (f.suspended, f.consecutive_init_failures, f.last_error),
                    Ok(None) => (false, 0, None),
                    Err(fault_err) => {
                        log::warn!(
                            "fault store read failed for `{}` ({fault_err:?}); failing closed as suspended while preserving corrupt file",
                            entry.plugin_id
                        );
                        (true, NORMAL_INIT_FAILURE_THRESHOLD, Some(fault_err as i32))
                    }
                },
                Err(_) => (false, 0, None),
            };
            let pending_corrupt_rollback = !fault_suspended
                && entry.manifest.is_none()
                && entry
                    .record
                    .as_ref()
                    .is_ok_and(|rec| rec.commit_state == UpdateCommitState::PendingFirstUse);

            if let Some(plugin) = self.plugins.get_mut(&entry.plugin_id) {
                plugin.enabled = enabled;
                let record_changed = plugin.record != entry.record
                    || plugin.manifest.is_some() != entry.manifest.is_some();
                let stopped_inst = if record_changed || !enabled {
                    let old_inst = plugin
                        .record
                        .as_ref()
                        .ok()
                        .map(|r| r.installation_id.clone());
                    plugin.stop_with_telemetry(&telemetry);
                    plugin.record = entry.record;
                    plugin.runtime_auto_paused = false;
                    plugin.init_retryable = pending_corrupt_rollback;
                    old_inst
                } else {
                    None
                };
                plugin.manifest = entry.manifest;
                plugin.workbench = entry.workbench;
                plugin.source_summaries = summaries;
                plugin.fault_suspended = fault_suspended;
                plugin.consecutive_init_failures = consecutive_init_failures;
                plugin.last_fault_error = last_fault_error;
                if record_changed || !enabled || scan_error.is_some() || fault_suspended {
                    plugin.failure = if fault_suspended { None } else { scan_error };
                    if pending_corrupt_rollback {
                        plugin.init_retryable = true;
                    }
                }
                // Static discovery NEVER starts Wasm plugins unconditionally.
                // Pure declarative packages apply immediately with 0 Wasm.
                plugin.restart = enabled
                    && is_declarative
                    && plugin.failure.is_none()
                    && !plugin.fault_suspended
                    && !plugin.runtime_auto_paused;
                if fault_suspended && enabled {
                    plugin.status = PluginStatus::FaultSuspended;
                    plugin.runtime_state = RuntimeState::FaultSuspended {
                        consecutive_init_failures,
                        last_error: last_fault_error,
                    };
                }
                if let Some(old_inst) = stopped_inst {
                    let plugin_id = entry.plugin_id.clone();
                    if plugin.manifest.is_none() || !enabled {
                        self.shared.assets.invalidate_installation(&old_inst);
                    }
                    self.shared
                        .subtitle_transfers
                        .revoke_installation(&old_inst);
                    self.fail_plugin_requests(&plugin_id, &old_inst, ErrorCode::Cancelled);
                }
            } else {
                let (status, runtime_state) = if !enabled {
                    (PluginStatus::Disabled, RuntimeState::Disabled)
                } else if fault_suspended {
                    (
                        PluginStatus::FaultSuspended,
                        RuntimeState::FaultSuspended {
                            consecutive_init_failures,
                            last_error: last_fault_error,
                        },
                    )
                } else if let Some(code) = scan_error {
                    (
                        PluginStatus::Failed(code),
                        RuntimeState::SecurityBlocked { code },
                    )
                } else {
                    (PluginStatus::Dormant, RuntimeState::Dormant)
                };
                self.plugins.insert(
                    entry.plugin_id,
                    Plugin {
                        failure: if fault_suspended { None } else { scan_error },
                        record: entry.record,
                        manifest: entry.manifest,
                        workbench: entry.workbench,
                        source_summaries: summaries,
                        enabled,
                        status,
                        runtime_state,
                        fault_suspended,
                        consecutive_init_failures,
                        last_fault_error,
                        runtime_auto_paused: false,
                        init_confirmed_in_process: false,
                        init_retryable: pending_corrupt_rollback,
                        binding: None,
                        sources: None,
                        control: None,
                        loading: None,
                        restart: enabled && is_declarative && !fault_suspended,
                        want_windows: BTreeSet::new(),
                        ui_windows: BTreeSet::new(),
                        attached: BTreeSet::new(),
                        pending_sends: VecDeque::new(),
                        standby_since: None,
                        standby_counted: false,
                        standby_missed_snapshot: false,
                        in_flight_transfers: 0,
                        global_updates: Vec::new(),
                    },
                );
            }
        }
        for upgrade in scan.pending_reviews {
            let active = self.reviews.values().any(|pending| {
                pending
                    .review
                    .as_ref()
                    .is_some_and(|r| r.manifest().id == upgrade.plugin_id)
            });
            if !active {
                self.official_reviews
                    .insert(upgrade.plugin_id, upgrade.review);
            }
        }
        self.surface_official_reviews();
        self.dirty = true;
    }
    pub(crate) fn surface_official_reviews(&mut self) {
        let Some(&window) = self.windows.keys().next() else {
            return;
        };
        let keys: Vec<String> = self.official_reviews.keys().cloned().collect();
        for plugin_id in keys {
            if self.review_slots.len() >= 2 {
                break;
            }
            let Some(review) = self.official_reviews.remove(&plugin_id) else {
                continue;
            };
            if let Err((review, _)) = self.try_present_package_review(window, review, None) {
                self.official_reviews.insert(plugin_id, *review);
                break;
            }
        }
    }
    fn loaded(&mut self, id: &str, ticket: Id, result: Result<Control, ErrorCode>) {
        let has_window = !self.windows.is_empty();
        let cancel = {
            let Some(state) = self.plugins.get_mut(id) else {
                return;
            };
            if state.loading.as_ref().is_none_or(|(t, _)| *t != ticket) {
                return;
            }
            state.loading.take().unwrap().1
        };
        match result {
            Ok(mut control) => {
                let valid = self.plugins.get(id).is_some_and(|state| {
                    !cancel.is_cancelled()
                        && state.enabled
                        && has_window
                        && state.record.as_ref().ok() == Some(control.installed())
                });
                if !valid {
                    control.stop();
                    if let Some(state) = self.plugins.get_mut(id) {
                        state.control = Some(control);
                    }
                    return;
                }
                let lease = self.shared.ledger.reserve(
                    &control.installed().installation_id,
                    &[(Resource::HostBytes, 2 << 20)],
                );
                let inst_id = control.installed().installation_id.clone();
                let digest = control.installed().digest;
                let assets = control.assets();
                self.shared.assets.insert(&inst_id, digest, assets);
                let state = self.plugins.get_mut(id).unwrap();
                match lease {
                    Ok(lease) => {
                        let workbench = control.shared_workbench();
                        let manifest = control.shared_manifest();
                        state.manifest = Some(manifest.clone());
                        state.workbench = workbench.clone();
                        state.binding = Some(Arc::new(Binding {
                            installed: control.installed().clone(),
                            manifest,
                            workbench,
                            alive: AtomicBool::new(true),
                            _lease: lease,
                        }));
                        let is_declarative = !control.has_wasm();
                        state.init_confirmed_in_process = is_declarative;
                        state.control = Some(control);
                        state.status = if is_declarative {
                            PluginStatus::Ready
                        } else {
                            PluginStatus::Loading
                        };
                        state.runtime_state = if is_declarative {
                            RuntimeState::DeclarativeApplied
                        } else {
                            RuntimeState::Loading
                        };
                        state.failure = None;
                    }
                    Err(error) => {
                        control.stop();
                        if !control.is_quiescent() {
                            self.retiring.push(control);
                        }
                        self.config.runtime.resources.diagnostics.record_error(
                            id,
                            DiagnosticSource::HostError,
                            error,
                            &format!("插件绑定预留配额失败 ({error:?})"),
                        );
                        self.handle_init_failure(id, InitFailureCause::ExternalOrHost(error));
                        return;
                    }
                }
            }
            Err(error) => {
                if cancel.is_cancelled() {
                    if let Some(state) = self.plugins.get_mut(id) {
                        state.restart = state.enabled && state.is_declarative();
                    }
                } else {
                    let cause = if matches!(
                        error,
                        ErrorCode::Unsupported
                            | ErrorCode::Cancelled
                            | ErrorCode::IoError
                            | ErrorCode::Backpressure
                            | ErrorCode::QuotaExceeded
                            | ErrorCode::StaleHandle
                            | ErrorCode::AuthFailed
                    ) {
                        InitFailureCause::ExternalOrHost(error)
                    } else {
                        InitFailureCause::WasmFault(error)
                    };
                    self.handle_init_failure(id, cause);
                    return;
                }
            }
        }
        self.dirty = true;
    }
    pub(crate) fn review(&mut self, window: Id, id: Id, path: PathBuf) -> Result<(), ErrorCode> {
        self.submit_package_review(
            window,
            id,
            "review",
            None,
            move |installer, resources, cancel| {
                Review::read_detailed(&path, &installer, &resources, &cancel)
            },
        )
    }

    pub(super) fn submit_package_review(
        &mut self,
        window: Id,
        id: Id,
        owner: &'static str,
        dev_source: Option<PathBuf>,
        build: impl FnOnce(Installer, Resources, CancelToken) -> Result<Review, DetailedError>
        + Send
        + 'static,
    ) -> Result<(), ErrorCode> {
        if self.review_slots.len() >= 2 {
            return Err(ErrorCode::Backpressure);
        }
        if self.active_window(window).is_none() {
            return Err(ErrorCode::Cancelled);
        }
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let installer = self.config.installer.clone();
        let resources = self.config.runtime.resources.clone();
        self.submit(true, owner, move || Work::Reviewed {
            id,
            result: guarded_detailed(|| build(installer, resources, worker_cancel)).map(Box::new),
        })?;
        self.reviews.insert(
            id,
            PendingReview {
                window,
                cancel,
                expires: Deadline::after(Duration::from_secs(300)),
                review: None,
            },
        );
        self.review_slots.insert(id);
        if let Some(path) = dev_source {
            self.dev_review_sources.insert(id, path);
        }
        Ok(())
    }

    pub(super) fn present_package_review(
        &mut self,
        window: Id,
        review: Review,
        dev_source: Option<PathBuf>,
    ) -> Result<(), ErrorCode> {
        self.try_present_package_review(window, review, dev_source)
            .map_err(|(_, err)| err)
    }

    fn try_present_package_review(
        &mut self,
        window: Id,
        mut review: Review,
        dev_source: Option<PathBuf>,
    ) -> Result<(), (Box<Review>, ErrorCode)> {
        if self.review_slots.len() >= 2 {
            return Err((Box::new(review), ErrorCode::Backpressure));
        }
        let Some(win) = self.active_window(window) else {
            return Err((Box::new(review), ErrorCode::Cancelled));
        };
        let inbox = win.inbox.clone();
        let id = match next_id().map(Id) {
            Ok(id) => id,
            Err(err) => return Err((Box::new(review), err)),
        };
        let lease = match self
            .shared
            .ledger
            .reserve("host-coordinator", &[(Resource::HostBytes, 2 << 20)])
        {
            Ok(lease) => lease,
            Err(err) => return Err((Box::new(review), err)),
        };
        let summary = Arc::new(ReviewSummary {
            id,
            manifest: review.manifest().clone(),
            digest: review.digest(),
            previous: review.previous().cloned(),
            archived: review.archived().cloned(),
            github: review.github().cloned(),
            _lease: lease,
        });
        if let Err(err) = inbox.push(Notice::Review(summary)) {
            return Err((Box::new(review), err));
        }
        review.refresh_expiry();
        self.reviews.insert(
            id,
            PendingReview {
                window,
                cancel: CancelToken::new(),
                expires: Deadline::after(Duration::from_secs(300)),
                review: Some(review),
            },
        );
        self.review_slots.insert(id);
        if let Some(path) = dev_source {
            self.dev_review_sources.insert(id, path);
        }
        Ok(())
    }

    /// Applies an in-place upgraded/reloaded [`Installed`] record onto an existing
    /// coordinator slot, tearing down the prior runtime, updating assets/summaries,
    /// and revoking prior subtitle transfers & requests. Returns `false` if the
    /// plugin slot no longer exists.
    pub(super) fn apply_updated_installation(
        &mut self,
        installed: &Installed,
        meta: Option<PackageMetadata>,
        force_enable: bool,
    ) -> bool {
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let manifest = meta.as_ref().map(|m| m.manifest.clone());
        let workbench = meta.as_ref().and_then(|m| m.workbench.clone());
        if let Some(m) = &meta {
            self.shared.assets.insert(
                &installed.installation_id,
                installed.digest,
                m.assets.clone(),
            );
        }
        let is_declarative = manifest.as_ref().is_some_and(|m| m.entry.is_none());
        let Some(state) = self.plugins.get_mut(&installed.plugin_id) else {
            return false;
        };
        if force_enable {
            self.config.disabled.remove(&installed.plugin_id);
        }
        let enabled = force_enable || !self.config.disabled.contains(&installed.plugin_id);
        let old_identity = state
            .record
            .as_ref()
            .ok()
            .map(|r| (r.installation_id.clone(), r.digest));
        let prev_ui = state.ui_windows.clone();
        state.stop_with_telemetry(&telemetry);
        if let Some(control) = state.control.take()
            && !control.is_quiescent()
        {
            self.retiring.push(control);
        }
        state.record = Ok(installed.clone());
        state.manifest = manifest;
        state.workbench = workbench;
        state.source_summaries = BTreeMap::new();
        if installed.commit_state != UpdateCommitState::PendingFirstUse
            || !installed.grants.contains(&Capability::MediaSource)
        {
            let _ = SourceSummaryStore::invalidate(
                &self.config.runtime.state_directory,
                &installed.installation_id,
            );
        }
        state.enabled = enabled;
        state.failure = None;
        state.fault_suspended = false;
        state.consecutive_init_failures = 0;
        state.last_fault_error = None;
        state.runtime_auto_paused = false;
        state.init_retryable = false;
        state.status = if enabled {
            PluginStatus::Dormant
        } else {
            PluginStatus::Disabled
        };
        state.runtime_state = if enabled {
            RuntimeState::Dormant
        } else {
            RuntimeState::Disabled
        };
        state.restart = enabled && is_declarative;
        if enabled && !is_declarative && !prev_ui.is_empty() {
            state.want_windows = prev_ui.clone();
            state.ui_windows = prev_ui;
        }
        if let Some((old_id, old_digest)) = old_identity {
            if old_digest != installed.digest {
                self.shared.assets.invalidate_version(&old_id, old_digest);
            }
            self.shared.subtitle_transfers.revoke_installation(&old_id);
            self.fail_plugin_requests(&installed.plugin_id, &old_id, ErrorCode::Cancelled);
        }
        self.dirty = true;
        true
    }
}
pub(super) fn remove_installation_data(
    setup: &Setup,
    installation_id: &str,
) -> Result<(), ErrorCode> {
    fn removed(result: std::io::Result<()>) -> Result<(), ErrorCode> {
        match result {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(ErrorCode::IoError),
        }
    }
    let origins = setup.state_directory.join("origins");
    for dir in [&setup.state_directory, &origins] {
        let path = dir.join(format!("{installation_id}.json"));
        let lock_path = path.with_extension("lock");
        let guard = iris_core::fs_util::lock_file(&lock_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })?;
        removed(std::fs::remove_file(path))?;
        drop(guard);
        removed(std::fs::remove_file(lock_path))?;
    }
    let _ = Storage::discard_staged_files(&setup.state_directory, installation_id);
    let _ = SourceSummaryStore::invalidate(&setup.state_directory, installation_id);
    removed(std::fs::remove_dir_all(
        setup.temporary_directory.join(installation_id),
    ))?;
    setup
        .vault
        .delete_scope(&format!("plugin-v2.{installation_id}"))
        .map_err(|_| ErrorCode::IoError)
}
pub(super) fn guarded<T>(f: impl FnOnce() -> Result<T, ErrorCode>) -> Result<T, ErrorCode> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(Err(ErrorCode::Internal))
}
pub(super) fn guarded_detailed<T>(
    f: impl FnOnce() -> Result<T, (ErrorCode, Option<String>)>,
) -> Result<T, (ErrorCode, Option<String>)> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or(Err((ErrorCode::Internal, None)))
}
