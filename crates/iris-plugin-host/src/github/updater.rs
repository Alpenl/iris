//! Managed background worker (`ThreadRole::PluginUpdater`) for npm-style GitHub plugin
//! installation fetches and multi-plugin automatic update checks.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::package::{Package, Provenance};
use iris_api::v2::ErrorCode;
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};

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
    pub current_version: String,
    pub source: GithubSourceRecord,
}

/// Asynchronous events emitted by [`PluginUpdaterHandle`] back to `PluginController`.
#[derive(Clone, Debug)]
pub enum PluginUpdaterEvent {
    InstallStarted {
        spec_label: String,
    },
    InstallFetched {
        spec_label: String,
        result: Result<(Vec<u8>, GithubSourceRecord), String>,
    },
    CheckBatchStarted {
        manual: bool,
        count: usize,
    },
    PluginUpdateFetched {
        plugin_id: String,
        plugin_name: String,
        new_version: String,
        download_url: String,
        bytes: Vec<u8>,
        source: GithubSourceRecord,
        manual: bool,
    },
    ReviewFetched {
        plugin_id: String,
        result: Result<(Vec<u8>, GithubSourceRecord), String>,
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

enum PendingJob {
    Install(GithubPluginSpec),
    Check {
        manual: bool,
        targets: Vec<GithubCheckTarget>,
    },
    ReviewFetch {
        plugin_id: String,
        download_url: String,
        source: GithubSourceRecord,
    },
    FetchRegistry,
}

struct SharedUpdaterQueue {
    jobs: VecDeque<PendingJob>,
    events: VecDeque<PluginUpdaterEvent>,
    worker_running: bool,
    active_install: Option<GithubPluginSpec>,
}

/// Handle to the background GitHub plugin installer & update checker.
pub struct PluginUpdaterHandle {
    enabled: bool,
    config: PluginUpdaterConfig,
    cancel: CancelToken,
    shutdown: Arc<AtomicBool>,
    queue: Arc<Mutex<SharedUpdaterQueue>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl PluginUpdaterHandle {
    /// Creates an inert handle that never spawns threads or performs network I/O
    /// (used by deterministic offline unit tests unless explicitly configured).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            config: PluginUpdaterConfig::default(),
            cancel: CancelToken::new(),
            shutdown: Arc::new(AtomicBool::new(true)),
            queue: Arc::new(Mutex::new(SharedUpdaterQueue {
                jobs: VecDeque::new(),
                events: VecDeque::new(),
                worker_running: false,
                active_install: None,
            })),
            waker: None,
        }
    }

    /// Creates a live handle backed by `config` and an optional window wakeup callback.
    pub fn new(config: PluginUpdaterConfig, waker: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            enabled: true,
            config,
            cancel: CancelToken::new(),
            shutdown: Arc::new(AtomicBool::new(false)),
            queue: Arc::new(Mutex::new(SharedUpdaterQueue {
                jobs: VecDeque::new(),
                events: VecDeque::new(),
                worker_running: false,
                active_install: None,
            })),
            waker,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled && !self.shutdown.load(Ordering::Acquire)
    }

    pub fn is_busy(&self) -> bool {
        let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.worker_running || !q.jobs.is_empty() || q.active_install.is_some()
    }

    /// Returns `true` when an install job matching `spec` is currently executing or queued.
    pub fn is_install_in_flight(&self, spec: &GithubPluginSpec) -> bool {
        let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.active_install
            .as_ref()
            .is_some_and(|active| active.matches_same_package(spec))
            || q.jobs.iter().any(|job| {
                matches!(job, PendingJob::Install(queued) if queued.matches_same_package(spec))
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

    /// Enqueues an npm-style GitHub plugin fetch + SHA-256 verification job.
    pub fn start_install(&self, spec: GithubPluginSpec) -> Result<(), String> {
        if !self.is_enabled() {
            return Err("当前插件更新器未启用".into());
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            let already_in_flight = q
                .active_install
                .as_ref()
                .is_some_and(|active| active.matches_same_package(&spec))
                || q.jobs.iter().any(|job| {
                    matches!(job, PendingJob::Install(queued) if queued.matches_same_package(&spec))
                });
            if already_in_flight {
                return Err("该插件正在拉取中，请稍候…".into());
            }
            if q.jobs.len() >= 8 {
                return Err("后台插件安装队列繁忙，请稍候重试".into());
            }
            q.jobs.push_back(PendingJob::Install(spec));
        }
        self.ensure_worker_spawned()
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
        download_url: String,
        source: GithubSourceRecord,
    ) -> Result<(), String> {
        if !self.is_enabled() {
            return Err("当前插件更新器未启用".into());
        }
        if source.archive_sha256.as_deref().is_none_or(str::is_empty) {
            return Err("缺少插件包 SHA-256 摘要，请重新检查更新".into());
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if q.jobs.len() >= 8 {
                return Err("后台插件下载队列繁忙，请稍候重试".into());
            }
            q.jobs.push_back(PendingJob::ReviewFetch {
                plugin_id,
                download_url,
                source,
            });
        }
        self.ensure_worker_spawned()
    }

    /// Enqueues a read-only community plugin & theme directory (`registry.json`) fetch on the
    /// existing [`ThreadRole::PluginUpdater`] worker, coalescing duplicate queued fetches.
    pub fn start_registry_fetch(&self) -> bool {
        if !self.is_enabled() {
            return false;
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if q.jobs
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
        self.shutdown.store(true, Ordering::Release);
        self.cancel.cancel();
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.jobs.clear();
        q.active_install = None;
    }

    fn ensure_worker_spawned(&self) -> Result<(), String> {
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if q.worker_running {
                return Ok(());
            }
            q.worker_running = true;
        }
        let config = self.config.clone();
        let cancel = self.cancel.clone();
        let shutdown = self.shutdown.clone();
        let queue = self.queue.clone();
        let waker = self.waker.clone();

        let spawned = spawn_thread(ThreadRole::PluginUpdater, move || {
            run_worker_loop(config, cancel, shutdown, queue, waker);
        });
        if let Err(err) = spawned {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            q.worker_running = false;
            q.jobs.clear();
            q.active_install = None;
            return Err(format!("启动插件更新后台线程失败：{err}"));
        }
        Ok(())
    }
}

impl Drop for PluginUpdaterHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn push_event(
    queue: &Mutex<SharedUpdaterQueue>,
    waker: &Option<Arc<dyn Fn() + Send + Sync>>,
    event: PluginUpdaterEvent,
) {
    {
        let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
        if q.events.len() < 128 {
            q.events.push_back(event);
        }
    }
    if let Some(wake) = waker {
        wake();
    }
}

fn run_worker_loop(
    config: PluginUpdaterConfig,
    cancel: CancelToken,
    shutdown: Arc<AtomicBool>,
    queue: Arc<Mutex<SharedUpdaterQueue>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    loop {
        if shutdown.load(Ordering::Acquire) || cancel.is_cancelled() {
            let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
            q.jobs.clear();
            q.active_install = None;
            q.worker_running = false;
            return;
        }

        let next_job = {
            let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
            match q.jobs.pop_front() {
                Some(job) => {
                    if let PendingJob::Install(ref spec) = job {
                        q.active_install = Some(spec.clone());
                    }
                    job
                }
                None => {
                    q.active_install = None;
                    q.worker_running = false;
                    return;
                }
            }
        };

        match next_job {
            PendingJob::Install(spec) => {
                let spec_label = spec.display_spec();
                push_event(
                    &queue,
                    &waker,
                    PluginUpdaterEvent::InstallStarted {
                        spec_label: spec_label.clone(),
                    },
                );
                let result = execute_install_fetch(&spec, &config, &cancel);
                let should_emit = !shutdown.load(Ordering::Acquire) && !cancel.is_cancelled();
                {
                    let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
                    q.active_install = None;
                    if should_emit && q.events.len() < 128 {
                        q.events
                            .push_back(PluginUpdaterEvent::InstallFetched { spec_label, result });
                    }
                }
                if should_emit && let Some(wake) = &waker {
                    wake();
                }
            }
            PendingJob::Check { manual, targets } => {
                push_event(
                    &queue,
                    &waker,
                    PluginUpdaterEvent::CheckBatchStarted {
                        manual,
                        count: targets.len(),
                    },
                );
                let mut checked = 0usize;
                let mut updates_found = 0usize;
                let mut errors = 0usize;
                for target in targets {
                    if shutdown.load(Ordering::Acquire) || cancel.is_cancelled() {
                        break;
                    }
                    checked += 1;
                    match execute_single_update_check(&target, manual, &config, &cancel) {
                        Ok(Some(fetched)) => {
                            updates_found += 1;
                            push_event(
                                &queue,
                                &waker,
                                PluginUpdaterEvent::PluginUpdateFetched {
                                    plugin_id: target.plugin_id,
                                    plugin_name: target.plugin_name,
                                    new_version: fetched.version,
                                    download_url: fetched.download_url,
                                    bytes: fetched.bytes,
                                    source: fetched.source,
                                    manual,
                                },
                            );
                        }
                        Ok(None) => {}
                        Err(err) => {
                            if shutdown.load(Ordering::Acquire) || cancel.is_cancelled() {
                                log::debug!(
                                    "github plugin update check cancelled for {}: {err}",
                                    target.plugin_id
                                );
                                break;
                            }
                            errors += 1;
                            log::warn!(
                                "github plugin update check failed for {}: {err}",
                                target.plugin_id
                            );
                            push_event(
                                &queue,
                                &waker,
                                PluginUpdaterEvent::PluginCheckFailed {
                                    plugin_id: target.plugin_id,
                                    plugin_name: target.plugin_name,
                                    error: err,
                                    manual,
                                },
                            );
                        }
                    }
                }
                if !shutdown.load(Ordering::Acquire) && !cancel.is_cancelled() {
                    push_event(
                        &queue,
                        &waker,
                        PluginUpdaterEvent::CheckBatchFinished {
                            manual,
                            checked,
                            updates_found,
                            errors,
                        },
                    );
                }
            }
            PendingJob::ReviewFetch {
                plugin_id,
                download_url,
                source,
            } => {
                let result = execute_review_fetch(&download_url, source, &config, &cancel);
                if !shutdown.load(Ordering::Acquire) && !cancel.is_cancelled() {
                    push_event(
                        &queue,
                        &waker,
                        PluginUpdaterEvent::ReviewFetched { plugin_id, result },
                    );
                }
            }
            PendingJob::FetchRegistry => {
                let result = fetch_plugin_registry(
                    &config.registry_url,
                    config.allow_loopback_http,
                    &cancel,
                );
                if !shutdown.load(Ordering::Acquire) && !cancel.is_cancelled() {
                    push_event(
                        &queue,
                        &waker,
                        PluginUpdaterEvent::RegistryFetched { result },
                    );
                }
            }
        }
    }
}

fn execute_review_fetch(
    download_url: &str,
    source: GithubSourceRecord,
    config: &PluginUpdaterConfig,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, GithubSourceRecord), String> {
    let expected_sha256 = source
        .archive_sha256
        .as_deref()
        .ok_or_else(|| "插件包缺少 SHA-256 摘要".to_owned())?;
    let bytes = download_verified_plugin_bytes(
        download_url,
        expected_sha256,
        config.allow_loopback_http,
        cancel,
    )?;
    Ok((bytes, source))
}

fn execute_install_fetch(
    spec: &GithubPluginSpec,
    config: &PluginUpdaterConfig,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, GithubSourceRecord), String> {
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
    let manifest = match Package::from_zip(&bytes, Provenance::User) {
        Ok(pkg) => pkg.manifest,
        Err(ErrorCode::InvalidArgument) => {
            if let Some(msg) =
                Package::diagnose_legacy_incompatibility(&bytes, crate::github::error_locale())
            {
                return Err(msg);
            }
            return Err(package_error(ErrorCode::InvalidArgument));
        }
        Err(err) => return Err(package_error(err)),
    };
    let compat = manifest.check_api_compatibility(iris_api::PLUGIN_API_VERSION);
    if !compat.is_compatible()
        && let Some(msg) = crate::format_api_incompatibility(&compat, crate::github::error_locale())
    {
        return Err(msg);
    }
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
    Ok((bytes, record))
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
    if let Some(inferred) = &resolved.inferred_version
        && !is_strictly_newer_version(inferred, &target.current_version)
    {
        return Ok(None);
    }

    let bytes = download_verified_plugin_bytes(
        &resolved.download_url,
        &resolved.sha256,
        config.allow_loopback_http,
        cancel,
    )?;
    let manifest = match Package::from_zip(&bytes, Provenance::User) {
        Ok(pkg) => pkg.manifest,
        Err(ErrorCode::InvalidArgument) => {
            if let Some(msg) =
                Package::diagnose_legacy_incompatibility(&bytes, crate::github::error_locale())
            {
                if !manual {
                    log::info!(
                        "Skipping background GitHub update for {}: legacy incompatible plugin manifest",
                        target.plugin_id
                    );
                    return Ok(None);
                }
                return Err(msg);
            }
            return Err(package_error(ErrorCode::InvalidArgument));
        }
        Err(err) => return Err(package_error(err)),
    };
    if manifest.id != target.plugin_id {
        return Err(format!(
            "远端插件包 ID（{}）与已安装插件（{}）不一致，已拦截更新",
            manifest.id, target.plugin_id
        ));
    }
    if !is_strictly_newer_version(&manifest.version, &target.current_version) {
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
            "插件包未通过来源或声明安全校验（第三方 GitHub 仓库不允许安装 iris.* 插件）"
        }
        ErrorCode::QuotaExceeded => "插件包大小或条目数超出限制",
        ErrorCode::InvalidArgument | ErrorCode::Unsupported => {
            "下载的文件不是有效的 .irisplugin 插件包或清单不合法"
        }
        _ => "解析下载的插件包失败",
    }
    .into()
}

#[cfg(test)]
#[path = "tests/updater.rs"]
mod tests;
