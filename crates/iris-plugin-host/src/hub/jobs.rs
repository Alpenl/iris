use super::{
    Binding, Notice, PluginStatus, ReviewSummary,
    worker::{PendingReview, Plugin, Worker},
};
use crate::{
    diagnostics::DiagnosticSource,
    installation::{GithubUpgradeDecision, Installed, Review},
    ledger::{Reservation, Resource},
    runtime::{Control, Setup},
};
use iris_api::v2::{ErrorCode, Id, Manifest};
use iris_base::rt::{CancelToken, Deadline};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub(super) type DetailedError = (ErrorCode, Option<String>);
pub(super) type DecisionResult<T> = Result<(T, Option<Arc<Manifest>>), DetailedError>;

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
        result: Result<(Installed, Option<Arc<Manifest>>), ErrorCode>,
    },
    Uninstalled {
        plugin: String,
        result: Result<(), ErrorCode>,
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
                match result {
                    Ok((record, manifest)) => {
                        self.set_dev_source(&record.plugin_id, dev_source);
                        let mut old_installation_id = None;
                        if let Some(state) = self.plugins.get_mut(&record.plugin_id) {
                            old_installation_id = state
                                .record
                                .as_ref()
                                .ok()
                                .map(|r| r.installation_id.clone());
                            state.stop();
                            if let Some(control) = state.control.take()
                                && !control.is_quiescent()
                            {
                                self.retiring.push(control);
                            }
                            state.record = Ok(record.clone());
                            state.manifest = manifest;
                            state.enabled = true;
                            state.failure = None;
                            state.restart = true;
                        } else {
                            self.plugins.insert(
                                record.plugin_id.clone(),
                                Plugin {
                                    record: Ok(record.clone()),
                                    manifest,
                                    enabled: true,
                                    status: PluginStatus::Dormant,
                                    failure: None,
                                    binding: None,
                                    sources: None,
                                    control: None,
                                    loading: None,
                                    restart: true,
                                    attached: BTreeSet::new(),
                                    global_updates: Vec::new(),
                                },
                            );
                        }
                        if let Some(old_id) = old_installation_id {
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
                        self.plugins.remove(&plugin);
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
                plugin.stop();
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
            if let Some(plugin) = self.plugins.get_mut(&entry.plugin_id) {
                plugin.enabled = enabled;
                if plugin.record != entry.record || !enabled {
                    plugin.stop();
                    plugin.record = entry.record;
                }
                plugin.manifest = entry.manifest;
                // Explicit reload is allowed to restart a failed module.
                plugin.restart = enabled;
                plugin.failure = plugin.record.as_ref().err().copied();
            } else {
                let status = entry
                    .record
                    .as_ref()
                    .map_or_else(|e| PluginStatus::Failed(*e), |_| PluginStatus::Dormant);
                self.plugins.insert(
                    entry.plugin_id,
                    Plugin {
                        failure: entry.record.as_ref().err().copied(),
                        record: entry.record,
                        manifest: entry.manifest,
                        enabled,
                        status,
                        binding: None,
                        sources: None,
                        control: None,
                        loading: None,
                        restart: enabled,
                        attached: BTreeSet::new(),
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
        let Some((window, inbox)) = self
            .windows
            .values()
            .next()
            .map(|w| (w.inbox.id, w.inbox.clone()))
        else {
            return;
        };
        let keys: Vec<String> = self.official_reviews.keys().cloned().collect();
        for plugin_id in keys {
            if self.review_slots.len() >= 2 {
                break;
            }
            let Some(mut review) = self.official_reviews.remove(&plugin_id) else {
                continue;
            };
            let Ok(id) = super::super::instance::next_id().map(Id) else {
                self.official_reviews.insert(plugin_id, review);
                break;
            };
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
            let pushed = summary.and_then(|summary| inbox.push(Notice::Review(summary)));
            if pushed.is_ok() {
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
            } else {
                self.official_reviews.insert(plugin_id, review);
                break;
            }
        }
    }
    fn loaded(&mut self, id: &str, ticket: Id, result: Result<Control, ErrorCode>) {
        let has_window = !self.windows.is_empty();
        let Some(state) = self.plugins.get_mut(id) else {
            return;
        };
        if state.loading.as_ref().is_none_or(|(t, _)| *t != ticket) {
            return;
        }
        let (_, cancel) = state.loading.take().unwrap();
        match result {
            Ok(mut control) => {
                if cancel.is_cancelled()
                    || !state.enabled
                    || !has_window
                    || state.record.as_ref().ok() != Some(control.installed())
                {
                    control.stop();
                    state.control = Some(control);
                    return;
                }
                let lease = self.shared.ledger.reserve(
                    &control.installed().installation_id,
                    &[(Resource::HostBytes, 2 << 20)],
                );
                match lease {
                    Ok(lease) => {
                        state.binding = Some(Arc::new(Binding {
                            installed: control.installed().clone(),
                            manifest: control.shared_manifest(),
                            alive: AtomicBool::new(true),
                            _lease: lease,
                        }));
                        state.control = Some(control);
                        state.status = PluginStatus::Loading;
                        state.failure = None;
                    }
                    Err(error) => {
                        control.stop();
                        state.control = Some(control);
                        state.status = PluginStatus::Failed(error);
                        state.failure = Some(error);
                        self.config.runtime.resources.diagnostics.record_error(
                            id,
                            DiagnosticSource::HostError,
                            error,
                            &format!("插件绑定预留配额失败 ({error:?})"),
                        );
                    }
                }
            }
            Err(error) => {
                if cancel.is_cancelled() {
                    state.restart = state.enabled;
                } else {
                    state.status = PluginStatus::Failed(error);
                    state.failure = Some(error);
                    self.config
                        .runtime
                        .resources
                        .diagnostics
                        .record_fallback_error(
                            id,
                            DiagnosticSource::HostError,
                            error,
                            &format!("插件加载失败 ({error:?})"),
                        );
                }
            }
        }
        self.dirty = true;
    }
    pub(crate) fn review(&mut self, window: Id, id: Id, path: PathBuf) -> Result<(), ErrorCode> {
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
        self.submit(true, "review", move || Work::Reviewed {
            id,
            result: guarded_detailed(|| {
                Review::read_detailed(&path, &installer, &resources, &worker_cancel)
            })
            .map(Box::new),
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
        Ok(())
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
