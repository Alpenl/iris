//! Managed background worker (`ThreadRole::PluginUpdater`) for npm-style GitHub plugin
//! installation fetches and multi-plugin automatic update checks.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use crate::package::{Package, Provenance};
use iris_api::v2::ErrorCode;
use iris_base::rt::{CancelCallbackRegistration, CancelToken, ThreadRole, spawn_thread};

use super::PrivatePlugin;
use super::registry::{DEFAULT_PLUGIN_REGISTRY_URL, PluginRegistry, fetch_plugin_registry};
use super::remote::{download_verified_plugin_bytes, resolve_github_plugin_release};
use super::spec::{
    GithubPluginSpec, GithubPluginTarget, GithubSourceRecord, is_strictly_newer_version,
};

pub const DEFAULT_GITHUB_WEB_BASE: &str = "https://github.com";
pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";

/// Configuration for [`PluginUpdaterHandle`].
#[derive(Clone, Debug)]
pub struct PluginUpdaterConfig {
    pub github_web_base: String,
    pub github_api_base: String,
    pub registry_url: String,
    pub allow_loopback_http: bool,
}

impl Default for PluginUpdaterConfig {
    fn default() -> Self {
        Self {
            github_web_base: DEFAULT_GITHUB_WEB_BASE.to_owned(),
            github_api_base: DEFAULT_GITHUB_API_BASE.to_owned(),
            registry_url: DEFAULT_PLUGIN_REGISTRY_URL.to_owned(),
            allow_loopback_http: false,
        }
    }
}

/// Snapshot of one installed GitHub plugin inspected during an update check pass.
#[derive(Clone, Debug)]
pub struct GithubCheckTarget {
    pub plugin_id: String,
    pub plugin_name: String,
    /// The installation record validates provenance independently of the package.
    /// An unreadable package has no trusted version and requires installer review.
    pub current_version: Option<String>,
    pub source: GithubSourceRecord,
}

/// Asynchronous events emitted by [`PluginUpdaterHandle`] back to `PluginController`.
#[derive(Clone, Debug)]
pub enum PluginUpdaterEvent {
    CheckBatchStarted {
        manual: bool,
        count: usize,
    },
    PluginUpdateFetched {
        plugin_id: String,
        new_version: String,
        download_url: String,
        bytes: Vec<u8>,
        source: GithubSourceRecord,
        manual: bool,
    },
    PluginCheckFailed {
        plugin_id: String,
        plugin_name: String,
        error: String,
        manual: bool,
    },
    CheckBatchFinished {
        manual: bool,
        checked: usize,
        updates_found: usize,
        errors: usize,
    },
    RegistryFetched {
        result: Result<PluginRegistry, String>,
    },
}

/// Credentials never enter the display spec, event queue, review or installation record.
pub enum GithubInstall {
    Public(GithubPluginSpec),
    Private {
        plugin: PrivatePlugin,
        token: String,
        session_cancel: CancelToken,
    },
}

impl GithubInstall {
    pub fn spec(&self) -> GithubPluginSpec {
        match self {
            Self::Public(spec) => spec.clone(),
            Self::Private { plugin, .. } => plugin.spec(),
        }
    }
}

// Only public GitHub packages have a persistent, automatically updatable origin.
// A private download is reviewed and installed like a manually selected local package.
type DownloadResult = Result<(Vec<u8>, Option<GithubSourceRecord>), String>;

/// A single request owns a private reply channel. A different window draining
/// registry/check events can neither receive the package nor initiate its review.
#[must_use = "dropping the receipt cancels this download"]
pub struct GithubDownload {
    result: mpsc::Receiver<DownloadResult>,
    cancel: CancelToken,
}

struct Reply {
    result: mpsc::Sender<DownloadResult>,
    cancel: CancelToken,
    _queued_cancel: CancelCallbackRegistration,
}

impl GithubDownload {
    fn new(updater: &PluginUpdaterHandle) -> Result<(Self, Reply), String> {
        let cancel = updater.cancel.child().map_err(|err| err.to_string())?;
        // Cancelled receipts must free their queue slot, credentials and UI
        // immediately, even while an unrelated update check occupies the worker.
        // Active downloads interrupt the socket and wake on worker return.
        let queue = Arc::downgrade(&updater.queue);
        let wake = updater.waker.clone();
        let remove_cancelled = Arc::new(move || {
            let Some(queue) = queue.upgrade() else { return };
            let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
            let before = q.jobs.len();
            q.jobs.retain(|job| match job {
                PendingJob::Install(_, reply) | PendingJob::ReviewFetch { reply, .. } => {
                    !reply.cancel.is_cancelled()
                }
                PendingJob::Check { .. } | PendingJob::FetchRegistry => true,
            });
            let removed = before != q.jobs.len();
            drop(q);
            if removed && let Some(wake) = &wake {
                wake();
            }
        });
        let queued_cancel = cancel
            .register_callback(remove_cancelled)
            .map_err(|err| err.to_string())?;
        let (tx, rx) = mpsc::channel();
        Ok((
            Self {
                result: rx,
                cancel: cancel.clone(),
            },
            Reply {
                result: tx,
                cancel,
                _queued_cancel: queued_cancel,
            },
        ))
    }

    pub fn take_result(&self) -> Option<DownloadResult> {
        if self.cancel.is_cancelled() {
            return Some(Err("Download cancelled".into()));
        }
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("Download interrupted".into())),
        }
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for GithubDownload {
    fn drop(&mut self) {
        self.cancel();
    }
}

enum PendingJob {
    Install(GithubInstall, Reply),
    Check {
        manual: bool,
        targets: Vec<GithubCheckTarget>,
    },
    ReviewFetch {
        plugin_id: String,
        version: String,
        download_url: String,
        source: GithubSourceRecord,
        reply: Reply,
    },
    FetchRegistry,
}

enum ActiveJob {
    Install(GithubPluginSpec),
    Check { manual: bool },
    ReviewFetch { plugin_id: String, version: String },
    FetchRegistry,
}

struct SharedUpdaterQueue {
    jobs: VecDeque<PendingJob>,
    events: VecDeque<PluginUpdaterEvent>,
    worker_running: bool,
    active_job: Option<ActiveJob>,
}

/// Handle to the background GitHub plugin installer & update checker.
pub struct PluginUpdaterHandle {
    config: PluginUpdaterConfig,
    cancel: CancelToken,
    queue: Arc<Mutex<SharedUpdaterQueue>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl PluginUpdaterHandle {
    /// Creates an inert handle that never spawns threads or performs network I/O
    /// (used by deterministic offline unit tests unless explicitly configured).
    pub fn disabled() -> Self {
        let cancel = CancelToken::new();
        cancel.cancel();
        Self {
            config: PluginUpdaterConfig::default(),
            cancel,
            queue: Arc::new(Mutex::new(SharedUpdaterQueue {
                jobs: VecDeque::new(),
                events: VecDeque::new(),
                worker_running: false,
                active_job: None,
            })),
            waker: None,
        }
    }

    /// Creates a live handle backed by `config` and an optional window wakeup callback.
    pub fn new(config: PluginUpdaterConfig, waker: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            config,
            cancel: CancelToken::new(),
            queue: Arc::new(Mutex::new(SharedUpdaterQueue {
                jobs: VecDeque::new(),
                events: VecDeque::new(),
                worker_running: false,
                active_job: None,
            })),
            waker,
        }
    }

    pub fn is_enabled(&self) -> bool {
        !self.cancel.is_cancelled()
    }

    pub fn is_busy(&self) -> bool {
        let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.worker_running || !q.jobs.is_empty() || q.active_job.is_some()
    }

    /// Returns `true` when an install job matching `spec` is currently executing or queued.
    pub fn is_install_in_flight(&self, spec: &GithubPluginSpec) -> bool {
        let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(&q.active_job, Some(ActiveJob::Install(active)) if active.matches_same_package(spec))
            || q.jobs.iter().any(|job| {
                matches!(job, PendingJob::Install(queued, _) if queued.spec().matches_same_package(spec))
            })
    }

    /// The display mirror contains no review authority.
    pub fn installing_spec(&self) -> Option<GithubPluginSpec> {
        let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ActiveJob::Install(spec)) = &q.active_job {
            return Some(spec.clone());
        }
        q.jobs.iter().find_map(|job| match job {
            PendingJob::Install(install, _) => Some(install.spec()),
            _ => None,
        })
    }

    /// Drains up to `limit` queued events without blocking.
    pub fn drain_events(&self, limit: usize) -> Vec<PluginUpdaterEvent> {
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = Vec::new();
        while out.len() < limit {
            let Some(ev) = q.events.pop_front() else {
                break;
            };
            out.push(ev);
        }
        out
    }

    /// Enqueues a GitHub plugin fetch + SHA-256 verification job.
    pub fn start_install(&self, install: GithubInstall) -> Result<GithubDownload, String> {
        if !self.is_enabled() {
            return Err("Plugin updater is currently disabled".into());
        }
        let (download, reply) = GithubDownload::new(self)?;
        if let GithubInstall::Private { session_cancel, .. } = &install {
            session_cancel
                .link(&download.cancel)
                .map_err(|_| "GitHub session ended")?;
        }
        let spec = install.spec();
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if download.cancel.is_cancelled() {
                return Err("Download cancelled".into());
            }
            let already_in_flight = matches!(&q.active_job, Some(ActiveJob::Install(active)) if active.matches_same_package(&spec))
                || q.jobs.iter().any(|job| {
                    matches!(job, PendingJob::Install(queued, _) if queued.spec().matches_same_package(&spec))
                });
            if already_in_flight {
                return Err("This plugin is already being fetched; please wait...".into());
            }
            if q.jobs.len() >= 8 {
                return Err(
                    "Background plugin install queue is busy; please try again later".into(),
                );
            }
            q.jobs.push_back(PendingJob::Install(install, reply));
        }
        self.ensure_worker_spawned()?;
        Ok(download)
    }

    /// Enqueues a batch update check for installed GitHub plugins.
    pub fn start_update_check(&self, manual: bool, targets: Vec<GithubCheckTarget>) -> bool {
        if !self.is_enabled() || targets.is_empty() {
            return false;
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            // Coalesce duplicate check requests if one is already queued, upgrading a
            // queued background check (`manual: false`) to `manual: true` when requested.
            if let Some(PendingJob::Check {
                manual: queued_manual,
                targets: queued_targets,
            }) = q
                .jobs
                .iter_mut()
                .find(|j| matches!(j, PendingJob::Check { .. }))
            {
                if manual && !*queued_manual {
                    *queued_manual = true;
                    for target in targets {
                        if let Some(existing) = queued_targets
                            .iter_mut()
                            .find(|t| t.plugin_id == target.plugin_id)
                        {
                            *existing = target;
                        } else {
                            queued_targets.push(target);
                        }
                    }
                } else {
                    return false;
                }
            } else if matches!(
                q.active_job,
                Some(ActiveJob::Check {
                    manual: active_manual
                }) if !manual || active_manual
            ) {
                return false;
            } else {
                if q.jobs.len() >= 8 {
                    return false;
                }
                q.jobs.push_back(PendingJob::Check { manual, targets });
            }
        }
        self.ensure_worker_spawned().is_ok()
    }

    /// Re-fetches and SHA-256-verifies a previously escalated GitHub plugin release
    /// on demand when the user opens the permission review dialog.
    pub fn start_review_fetch(
        &self,
        plugin_id: String,
        version: String,
        download_url: String,
        source: GithubSourceRecord,
    ) -> Result<GithubDownload, String> {
        if !self.is_enabled() {
            return Err("Plugin updater is currently disabled".into());
        }
        if source.archive_sha256.as_deref().is_none_or(str::is_empty) {
            return Err(
                "Missing plugin package SHA-256 digest; please check for updates again".into(),
            );
        }
        let (download, reply) = GithubDownload::new(self)?;
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if download.cancel.is_cancelled() {
                return Err("Download cancelled".into());
            }
            let already_in_flight = matches!(
                &q.active_job,
                Some(ActiveJob::ReviewFetch {
                    plugin_id: active_id,
                    version: active_ver,
                }) if *active_id == plugin_id && *active_ver == version
            ) || q.jobs.iter().any(|job| {
                matches!(
                    job,
                    PendingJob::ReviewFetch {
                        plugin_id: queued_id,
                        version: queued_ver,
                        ..
                    } if *queued_id == plugin_id && *queued_ver == version
                )
            });
            if already_in_flight {
                return Err(
                    "This plugin update is already being downloaded; please wait...".into(),
                );
            }
            if q.jobs.len() >= 8 {
                return Err(
                    "Background plugin download queue is busy; please try again later".into(),
                );
            }
            q.jobs.push_back(PendingJob::ReviewFetch {
                plugin_id,
                version,
                download_url,
                source,
                reply,
            });
        }
        self.ensure_worker_spawned()?;
        Ok(download)
    }

    /// Enqueues a read-only community plugin & theme directory (`registry.json`) fetch on the
    /// existing [`ThreadRole::PluginUpdater`] worker, coalescing duplicate active or queued fetches.
    pub fn start_registry_fetch(&self) -> bool {
        if !self.is_enabled() {
            return false;
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(q.active_job, Some(ActiveJob::FetchRegistry))
                || q.jobs
                    .iter()
                    .any(|j| matches!(j, PendingJob::FetchRegistry))
            {
                return false;
            }
            if q.jobs.len() >= 8 {
                return false;
            }
            q.jobs.push_back(PendingJob::FetchRegistry);
        }
        self.ensure_worker_spawned().is_ok()
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.jobs.clear();
        q.active_job = None;
    }

    fn ensure_worker_spawned(&self) -> Result<(), String> {
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if self.cancel.is_cancelled() {
                q.jobs.clear();
                return Err("Plugin updater is currently disabled".into());
            }
            if q.worker_running {
                return Ok(());
            }
            q.worker_running = true;
        }
        let worker = UpdaterWorker {
            config: self.config.clone(),
            cancel: self.cancel.clone(),
            queue: self.queue.clone(),
            waker: self.waker.clone(),
        };

        let spawned = spawn_thread(ThreadRole::PluginUpdater, move || {
            worker.run();
        });
        if let Err(err) = spawned {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            q.worker_running = false;
            q.jobs.clear();
            q.active_job = None;
            return Err(format!(
                "Failed to start plugin updater background thread: {err}"
            ));
        }
        Ok(())
    }
}

impl Drop for PluginUpdaterHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Owns the running slot until the queue drains or the worker unwinds.
struct WorkerRunningGuard<'a>(Option<&'a Mutex<SharedUpdaterQueue>>);

impl Drop for WorkerRunningGuard<'_> {
    fn drop(&mut self) {
        let Some(queue) = self.0 else { return };
        let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.active_job = None;
        q.worker_running = false;
    }
}

impl WorkerRunningGuard<'_> {
    fn pop_next_job(&mut self, cancel: &CancelToken) -> Option<PendingJob> {
        let mut q = self.0?.lock().unwrap_or_else(PoisonError::into_inner);
        if cancel.is_cancelled() {
            q.jobs.clear();
        }
        let Some(job) = q.jobs.pop_front() else {
            // Relinquish ownership under the same lock that allows another
            // worker to start. Drop must never clear its successor's job.
            q.active_job = None;
            q.worker_running = false;
            self.0 = None;
            return None;
        };
        q.active_job = Some(match &job {
            PendingJob::Install(install, _) => ActiveJob::Install(install.spec()),
            PendingJob::Check { manual, .. } => ActiveJob::Check { manual: *manual },
            PendingJob::ReviewFetch {
                plugin_id, version, ..
            } => ActiveJob::ReviewFetch {
                plugin_id: plugin_id.clone(),
                version: version.clone(),
            },
            PendingJob::FetchRegistry => ActiveJob::FetchRegistry,
        });
        Some(job)
    }
}

struct UpdaterWorker {
    config: PluginUpdaterConfig,
    cancel: CancelToken,
    queue: Arc<Mutex<SharedUpdaterQueue>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl UpdaterWorker {
    fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn push_event(&self, event: PluginUpdaterEvent) {
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if q.events.len() < 128 {
                q.events.push_back(event);
            }
        }
        if let Some(wake) = &self.waker {
            wake();
        }
    }

    fn clear_active_job(&self) {
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.active_job = None;
    }

    fn run(self) {
        let mut guard = WorkerRunningGuard(Some(&self.queue));
        while let Some(job) = guard.pop_next_job(&self.cancel) {
            match job {
                PendingJob::Install(install, reply) => {
                    self.download(reply, |cancel| match install {
                        GithubInstall::Public(spec) => {
                            execute_install_fetch(&spec, &self.config, cancel)
                        }
                        GithubInstall::Private { plugin, token, .. } => {
                            let bytes = plugin.download(&token, cancel)?;
                            validate_install(&bytes)?;
                            Ok((bytes, None))
                        }
                    });
                }
                PendingJob::Check { manual, targets } => {
                    self.run_check_batch(manual, targets);
                    self.clear_active_job();
                }
                PendingJob::ReviewFetch {
                    download_url,
                    source,
                    reply,
                    ..
                } => {
                    self.download(reply, |cancel| {
                        execute_review_fetch(&download_url, source, &self.config, cancel)
                    });
                }
                PendingJob::FetchRegistry => {
                    self.run_registry_fetch();
                    self.clear_active_job();
                }
            }
        }
    }

    fn download(&self, reply: Reply, fetch: impl FnOnce(&CancelToken) -> DownloadResult) {
        if !reply.cancel.is_cancelled() {
            let result = fetch(&reply.cancel);
            if !reply.cancel.is_cancelled() {
                let _ = reply.result.send(result);
            }
        }
        self.clear_active_job();
        if !self.is_stopped()
            && let Some(wake) = &self.waker
        {
            wake();
        }
    }

    fn run_check_batch(&self, manual: bool, targets: Vec<GithubCheckTarget>) {
        self.push_event(PluginUpdaterEvent::CheckBatchStarted {
            manual,
            count: targets.len(),
        });
        let mut checked = 0usize;
        let mut updates_found = 0usize;
        let mut errors = 0usize;
        for target in targets {
            if self.is_stopped() {
                break;
            }
            checked += 1;
            match execute_single_update_check(&target, manual, &self.config, &self.cancel) {
                Ok(Some(fetched)) => {
                    updates_found += 1;
                    self.push_event(PluginUpdaterEvent::PluginUpdateFetched {
                        plugin_id: target.plugin_id,
                        new_version: fetched.version,
                        download_url: fetched.download_url,
                        bytes: fetched.bytes,
                        source: fetched.source,
                        manual,
                    });
                }
                Ok(None) => {}
                Err(err) if self.is_stopped() => {
                    log::debug!(
                        "github plugin update check cancelled for {}: {err}",
                        target.plugin_id
                    );
                    break;
                }
                Err(err) => {
                    errors += 1;
                    log::warn!(
                        "github plugin update check failed for {}: {err}",
                        target.plugin_id
                    );
                    self.push_event(PluginUpdaterEvent::PluginCheckFailed {
                        plugin_id: target.plugin_id,
                        plugin_name: target.plugin_name,
                        error: err,
                        manual,
                    });
                }
            }
        }
        if !self.is_stopped() {
            self.push_event(PluginUpdaterEvent::CheckBatchFinished {
                manual,
                checked,
                updates_found,
                errors,
            });
        }
    }

    fn run_registry_fetch(&self) {
        let result = fetch_plugin_registry(
            &self.config.registry_url,
            self.config.allow_loopback_http,
            &self.cancel,
        );
        if !self.is_stopped() {
            self.push_event(PluginUpdaterEvent::RegistryFetched { result });
        }
    }
}

fn execute_review_fetch(
    download_url: &str,
    source: GithubSourceRecord,
    config: &PluginUpdaterConfig,
    cancel: &CancelToken,
) -> DownloadResult {
    let expected_sha256 = source
        .archive_sha256
        .as_deref()
        .ok_or_else(|| "Plugin package is missing a SHA-256 digest".to_owned())?;
    let bytes = download_verified_plugin_bytes(
        download_url,
        expected_sha256,
        config.allow_loopback_http,
        cancel,
    )?;
    Ok((bytes, Some(source)))
}

fn validate_install(bytes: &[u8]) -> Result<iris_api::v2::Manifest, String> {
    let manifest = Package::from_zip(bytes, Provenance::User)
        .map_err(package_error)?
        .manifest;
    let compat = manifest.check_api_compatibility(iris_api::PLUGIN_API_VERSION);
    if !compat.is_compatible()
        && let Some(msg) = crate::format_api_incompatibility(&compat, crate::github::error_locale())
    {
        return Err(msg);
    }
    Ok(manifest)
}

fn execute_install_fetch(
    spec: &GithubPluginSpec,
    config: &PluginUpdaterConfig,
    cancel: &CancelToken,
) -> DownloadResult {
    let resolved = resolve_github_plugin_release(
        spec,
        None,
        &config.github_web_base,
        &config.github_api_base,
        config.allow_loopback_http,
        cancel,
    )?;
    let bytes = download_verified_plugin_bytes(
        &resolved.download_url,
        &resolved.sha256,
        config.allow_loopback_http,
        cancel,
    )?;
    let manifest = validate_install(&bytes)?;
    let pinned_tag = match &spec.target {
        GithubPluginTarget::Latest => None,
        GithubPluginTarget::Tag(tag) => Some(tag.clone()),
    };
    let auto_update = pinned_tag.is_none();
    let release_tag = resolved
        .release_tag
        .or_else(|| Some(format!("v{}", manifest.version)));
    let record = GithubSourceRecord {
        owner: resolved.owner,
        repo: resolved.repo,
        pinned_tag,
        release_tag,
        archive_sha256: Some(resolved.sha256),
        auto_update,
    };
    Ok((bytes, Some(record)))
}

#[derive(Debug)]
struct FetchedUpdate {
    version: String,
    download_url: String,
    bytes: Vec<u8>,
    source: GithubSourceRecord,
}

fn execute_single_update_check(
    target: &GithubCheckTarget,
    manual: bool,
    config: &PluginUpdaterConfig,
    cancel: &CancelToken,
) -> Result<Option<FetchedUpdate>, String> {
    if target.source.is_pinned() {
        return Ok(None);
    }
    let spec = GithubPluginSpec {
        owner: target.source.owner.clone(),
        repo: target.source.repo.clone(),
        target: GithubPluginTarget::Latest,
        asset_hint: None,
    };
    let resolved = resolve_github_plugin_release(
        &spec,
        Some(&target.plugin_id),
        &config.github_web_base,
        &config.github_api_base,
        config.allow_loopback_http,
        cancel,
    )?;

    // Fast path 1: identical outer `.irisplugin` archive SHA-256 -> zero binary download.
    if target.source.archive_sha256.as_deref() == Some(resolved.sha256.as_str()) {
        return Ok(None);
    }
    // Fast path 2: inferred version from filename/manifest/tag is `<= current_version` -> zero download.
    if let (Some(inferred), Some(current)) = (&resolved.inferred_version, &target.current_version)
        && !is_strictly_newer_version(inferred, current)
    {
        return Ok(None);
    }

    let bytes = download_verified_plugin_bytes(
        &resolved.download_url,
        &resolved.sha256,
        config.allow_loopback_http,
        cancel,
    )?;
    let manifest = Package::from_zip(&bytes, Provenance::User)
        .map_err(package_error)?
        .manifest;
    if manifest.id != target.plugin_id {
        return Err(format!(
            "Remote plugin package ID ({}) does not match installed plugin ({}); update blocked",
            manifest.id, target.plugin_id
        ));
    }
    if let Some(current) = &target.current_version
        && !is_strictly_newer_version(&manifest.version, current)
    {
        return Ok(None);
    }
    let compat = manifest.check_api_compatibility(iris_api::PLUGIN_API_VERSION);
    if !compat.is_compatible() {
        if !manual {
            log::info!(
                "Skipping background GitHub update for {} v{}: incompatible plugin API version",
                target.plugin_id,
                manifest.version
            );
            return Ok(None);
        }
        if let Some(msg) = crate::format_api_incompatibility(&compat, crate::github::error_locale())
        {
            return Err(msg);
        }
    }

    let mut updated_source = target.source.clone();
    updated_source.release_tag = resolved
        .release_tag
        .or_else(|| Some(format!("v{}", manifest.version)));
    updated_source.archive_sha256 = Some(resolved.sha256);

    Ok(Some(FetchedUpdate {
        version: manifest.version,
        download_url: resolved.download_url,
        bytes,
        source: updated_source,
    }))
}

fn package_error(error: ErrorCode) -> String {
    match error {
        ErrorCode::Denied => {
            "Plugin package failed provenance or declaration security checks (third-party GitHub repositories cannot install iris.* plugins)"
        }
        ErrorCode::QuotaExceeded => "Plugin package size or entry count exceeds safety limit",
        ErrorCode::InvalidArgument | ErrorCode::Unsupported => {
            "Downloaded file is not a valid .irisplugin package or has an invalid manifest"
        }
        _ => "Failed to parse downloaded plugin package",
    }
    .into()
}

#[cfg(test)]
#[path = "tests/updater.rs"]
mod tests;
