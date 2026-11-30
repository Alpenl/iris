//! Managed background worker (`ThreadRole::PluginUpdater`) for npm-style GitHub plugin
//! installation fetches and multi-plugin automatic update checks.

use std::collections::VecDeque;
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use iris_api::v2::{MESSAGE_LIMIT, Manifest};
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};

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
    pub allow_loopback_http: bool,
}

impl Default for PluginUpdaterConfig {
    fn default() -> Self {
        Self {
            github_web_base: DEFAULT_GITHUB_WEB_BASE.to_owned(),
            github_api_base: DEFAULT_GITHUB_API_BASE.to_owned(),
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
}

enum PendingJob {
    Install(GithubPluginSpec),
    Check {
        manual: bool,
        targets: Vec<GithubCheckTarget>,
    },
}

struct SharedUpdaterQueue {
    jobs: VecDeque<PendingJob>,
    events: VecDeque<PluginUpdaterEvent>,
    worker_running: bool,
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
            })),
            waker,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled && !self.shutdown.load(Ordering::Acquire)
    }

    pub fn is_busy(&self) -> bool {
        let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.worker_running || !q.jobs.is_empty()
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
            // Coalesce duplicate check requests if one is already queued.
            if q.jobs.iter().any(|j| matches!(j, PendingJob::Check { .. })) {
                return false;
            }
            if q.jobs.len() >= 8 {
                return false;
            }
            q.jobs.push_back(PendingJob::Check { manual, targets });
        }
        self.ensure_worker_spawned().is_ok()
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.cancel.cancel();
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.jobs.clear();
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
            q.worker_running = false;
            return;
        }

        let next_job = {
            let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
            match q.jobs.pop_front() {
                Some(job) => job,
                None => {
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
                if !shutdown.load(Ordering::Acquire) && !cancel.is_cancelled() {
                    push_event(
                        &queue,
                        &waker,
                        PluginUpdaterEvent::InstallFetched { spec_label, result },
                    );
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
                    match execute_single_update_check(&target, &config, &cancel) {
                        Ok(Some((new_version, bytes, source))) => {
                            updates_found += 1;
                            push_event(
                                &queue,
                                &waker,
                                PluginUpdaterEvent::PluginUpdateFetched {
                                    plugin_id: target.plugin_id,
                                    plugin_name: target.plugin_name,
                                    new_version,
                                    bytes,
                                    source,
                                    manual,
                                },
                            );
                        }
                        Ok(None) => {}
                        Err(err) => {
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
        }
    }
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
    let manifest = peek_manifest_without_side_effects(&bytes)?;
    if manifest.id.to_ascii_lowercase().starts_with("iris.") {
        return Err("不允许从第三方 GitHub 仓库安装官方保留前缀（iris.*）插件".into());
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

fn execute_single_update_check(
    target: &GithubCheckTarget,
    config: &PluginUpdaterConfig,
    cancel: &CancelToken,
) -> Result<Option<(String, Vec<u8>, GithubSourceRecord)>, String> {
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
    let manifest = peek_manifest_without_side_effects(&bytes)?;
    if manifest.id != target.plugin_id {
        return Err(format!(
            "远端插件包 ID（{}）与已安装插件（{}）不一致，已拦截更新",
            manifest.id, target.plugin_id
        ));
    }
    if !is_strictly_newer_version(&manifest.version, &target.current_version) {
        return Ok(None);
    }

    let mut updated_source = target.source.clone();
    updated_source.release_tag = resolved
        .release_tag
        .or_else(|| Some(format!("v{}", manifest.version)));
    updated_source.archive_sha256 = Some(resolved.sha256);

    Ok(Some((manifest.version, bytes, updated_source)))
}

/// Reads and validates `plugin.json` from a `.irisplugin` archive in memory
/// without mutating global log redaction registries before host review/approval.
fn peek_manifest_without_side_effects(bytes: &[u8]) -> Result<Manifest, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| "下载的文件不是有效的 .irisplugin 压缩包".to_owned())?;
    let file = zip
        .by_name("plugin.json")
        .map_err(|_| "插件包内缺少 plugin.json 清单文件".to_owned())?;
    if file.size() > MESSAGE_LIMIT as u64 {
        return Err("插件包 plugin.json 超出大小上限".into());
    }
    let mut raw = Vec::new();
    file.take(MESSAGE_LIMIT as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "读取插件包 plugin.json 失败".to_owned())?;
    let manifest: Manifest = iris_core::bounded_json::decode_exact(&raw, MESSAGE_LIMIT)
        .map_err(|_| "解析插件包 plugin.json 失败（协议或字段不兼容）".to_owned())?;
    manifest
        .validate()
        .map_err(|_| "插件包 plugin.json 校验未通过".to_owned())?;
    crate::validation::manifest(&manifest)
        .map_err(|_| "插件包声明的标识符或能力格式不合法".to_owned())?;
    Ok(manifest)
}
