//! Developer-mode coordinator
//! operations for local plugin directory review, hot-reload, and in-memory
//! dev source tracking.

use std::{
    path::PathBuf,
    sync::{Arc, PoisonError},
    time::Duration,
};

use iris_api::v2::{ErrorCode, Id};
use iris_base::rt::{CancelToken, Deadline};

use super::{
    Client, Command, Notice, PluginStatus, ReviewSummary, RuntimeState,
    client::ClientState,
    jobs::{DecisionResult, Work, guarded_detailed},
    worker::{PendingReview, PendingUpgrade, Worker},
};
use crate::{
    diagnostics::DiagnosticSource,
    installation::{DevReloadDecision, Review, SourceSummaryStore},
    ledger::Resource,
};
use std::collections::BTreeMap;

impl Client {
    pub(crate) fn dev_review_path(&self, path: PathBuf) -> Result<Id, ErrorCode> {
        let (_, inbox) = self.live()?;
        if path.as_os_str().len() > 32_768 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let id = Id(super::super::instance::next_id()?);
        self.queue(Command::DevReview {
            window: inbox.id,
            id,
            path,
        })?;
        Ok(id)
    }

    pub(crate) fn dev_reload(&self, plugin: &str, path: Option<PathBuf>) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        if path.as_ref().is_some_and(|p| p.as_os_str().len() > 32_768) {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.queue(Command::DevReload {
            window: inbox.id,
            plugin: plugin.into(),
            path,
        })
    }

    pub(crate) fn dev_source_path(&self, plugin: &str) -> Option<PathBuf> {
        let ClientState::Connected { hub, .. } = &self.state else {
            return None;
        };
        hub.0
            .0
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dev_sources
            .get(plugin)
            .cloned()
    }
}

impl Worker {
    pub(crate) fn set_dev_source(&self, plugin_id: &str, path: Option<PathBuf>) {
        let mut gate = self
            .shared
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match path {
            Some(p) => {
                gate.dev_sources.insert(plugin_id.to_owned(), p);
            }
            None => {
                gate.dev_sources.remove(plugin_id);
            }
        }
    }

    fn get_dev_source(&self, plugin_id: &str) -> Option<PathBuf> {
        self.shared
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dev_sources
            .get(plugin_id)
            .cloned()
    }

    pub(crate) fn review_dev_path(
        &mut self,
        window: Id,
        id: Id,
        path: PathBuf,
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
        let job_path = path.clone();
        self.submit(true, "dev-review", move || Work::Reviewed {
            id,
            result: guarded_detailed(|| {
                installer.review_dev_path_detailed(&job_path, &resources, &worker_cancel)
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
        self.dev_review_sources.insert(id, path);
        Ok(())
    }

    pub(crate) fn submit_dev_reload(
        &mut self,
        window: Id,
        plugin: String,
        path: Option<PathBuf>,
    ) -> Result<(), ErrorCode> {
        if self.active_window(window).is_none() {
            return Err(ErrorCode::Cancelled);
        }
        if self.config.installer.is_bundled(&plugin) {
            return Err(ErrorCode::Denied);
        }
        if self.uninstalling.contains_key(&plugin) {
            return Err(ErrorCode::Backpressure);
        }
        let Some(target_path) = path.or_else(|| self.get_dev_source(&plugin)) else {
            self.error(
                window,
                Some(plugin),
                None,
                ErrorCode::StaleHandle,
                Some("未关联本地开发目录，请先从开发目录加载或指定路径".into()),
            );
            return Ok(());
        };
        let installer = self.config.installer.clone();
        let resources = self.config.runtime.resources.clone();
        let job_id = Id(super::super::instance::next_id()?);
        let cancel = CancelToken::new();
        let job_cancel = cancel.clone();
        let job_plugin = plugin.clone();
        let job_path = target_path.clone();
        self.submit(true, "dev-reload", move || Work::DevReloaded {
            job_id,
            window,
            plugin: job_plugin.clone(),
            path: job_path.clone(),
            result: guarded_detailed(|| {
                let decision = installer.apply_or_review_dev_reload_detailed(
                    &job_plugin,
                    &job_path,
                    &resources,
                    &job_cancel,
                )?;
                let meta = match &decision {
                    DevReloadDecision::Applied { installed, .. } => {
                        installer.read_package_meta(installed, None)
                    }
                    DevReloadDecision::Escalated { .. } => None,
                };
                Ok((decision, meta))
            }),
        })?;
        self.upgrade_jobs.insert(
            job_id,
            PendingUpgrade {
                plugin_id: Some(plugin),
                github_repo: None,
                cancel,
            },
        );
        Ok(())
    }

    pub(crate) fn on_dev_reloaded(
        &mut self,
        job_id: Id,
        window: Id,
        plugin: &str,
        path: PathBuf,
        result: DecisionResult<DevReloadDecision>,
    ) {
        let cancelled = self
            .upgrade_jobs
            .remove(&job_id)
            .is_some_and(|job| job.cancel.is_cancelled());
        match result {
            Ok((DevReloadDecision::Applied { installed, version }, meta)) => {
                let installed = *installed;
                if self.shutdown
                    || cancelled
                    || self.uninstalling.contains_key(&installed.plugin_id)
                {
                    return;
                }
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
                    return;
                };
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
                let _ = SourceSummaryStore::invalidate(
                    &self.config.runtime.state_directory,
                    &installed.installation_id,
                );
                state.enabled = true;
                state.failure = None;
                state.fault_suspended = false;
                state.consecutive_init_failures = 0;
                state.last_fault_error = None;
                state.runtime_auto_paused = false;
                state.status = PluginStatus::Dormant;
                state.runtime_state = RuntimeState::Dormant;
                state.restart = is_declarative;
                if !is_declarative && !prev_ui.is_empty() {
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
                self.set_dev_source(&installed.plugin_id, Some(path));
                self.config.runtime.resources.diagnostics.record_lifecycle(
                    &installed.plugin_id,
                    &format!("开发目录热重载完成 (v{version})"),
                );
                self.config.disabled.remove(&installed.plugin_id);
                self.dirty = true;
                if let Some(win) = self.active_window(window)
                    && let Err(err) = win.inbox.push(Notice::Installed(installed))
                {
                    log::warn!("failed to deliver dev-reload Installed notice: {err:?}");
                }
            }
            Ok((
                DevReloadDecision::Escalated {
                    plugin_id,
                    version,
                    new_permissions,
                    network_changed,
                    prior_manifest_unavailable,
                    review,
                },
                _,
            )) => {
                if self.shutdown
                    || cancelled
                    || self.uninstalling.contains_key(&plugin_id)
                    || !self.plugins.contains_key(&plugin_id)
                {
                    return;
                }
                let reason = if prior_manifest_unavailable {
                    "原插件清单不可读"
                } else if !new_permissions.is_empty() && network_changed {
                    "新增权限且网络规则变更"
                } else if !new_permissions.is_empty() {
                    "新增权限"
                } else {
                    "网络规则变更"
                };
                self.config.runtime.resources.diagnostics.record_lifecycle(
                    &plugin_id,
                    &format!("开发目录重载触发权限审核 (v{version} · {reason})"),
                );
                if let Err(err) = self.present_dev_review(window, *review, path) {
                    self.error(window, Some(plugin_id), None, err, None);
                }
            }
            Err((error, message)) => {
                if cancelled && error == ErrorCode::Cancelled {
                    return;
                }
                self.config.runtime.resources.diagnostics.record_error(
                    plugin,
                    DiagnosticSource::HostError,
                    error,
                    &format!("开发目录热重载失败 ({error:?})"),
                );
                self.error(window, Some(plugin.to_owned()), None, error, message);
            }
        }
    }

    fn present_dev_review(
        &mut self,
        window: Id,
        mut review: Review,
        path: PathBuf,
    ) -> Result<(), ErrorCode> {
        if self.review_slots.len() >= 2 {
            return Err(ErrorCode::Backpressure);
        }
        let Some(win) = self.active_window(window) else {
            return Err(ErrorCode::Cancelled);
        };
        let inbox = win.inbox.clone();
        let id = super::super::instance::next_id().map(Id)?;
        let lease = self
            .shared
            .ledger
            .reserve("host-coordinator", &[(Resource::HostBytes, 2 << 20)])?;
        let summary = Arc::new(ReviewSummary {
            id,
            manifest: review.manifest().clone(),
            digest: review.digest(),
            previous: review.previous().cloned(),
            archived: review.archived().cloned(),
            github: review.github().cloned(),
            _lease: lease,
        });
        inbox.push(Notice::Review(summary))?;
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
        self.dev_review_sources.insert(id, path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::{installation::Installer, runtime::Setup, services::Resources};
    use iris_api::v2::{Capability, Generation};
    use iris_core::vault::CredentialVault;
    use std::{
        collections::BTreeSet,
        path::Path,
        sync::Arc,
        time::{Duration, Instant},
    };

    fn write_dev_dir(dir: &Path, id: &str, version: &str, perms: &[&str], toast_msg: &str) {
        let reply = format!(r#"{{"ok":[{{"command":"show_toast","message":"{toast_msg}"}}]}}"#);
        let data = reply
            .bytes()
            .map(|b| format!("\\{b:02x}"))
            .collect::<String>();
        let wasm = wat::parse_str(format!(
            r#"(module
                (memory (export "memory") 2 4)
                (data (i32.const 2048) "{data}")
                (func (export "iris_abi_version") (result i32) i32.const 2)
                (func (export "iris_alloc") (param i32) (result i32) i32.const 8192)
                (func (export "iris_dealloc") (param i32 i32))
                (func (export "iris_on_event") (param i32 i32) (result i64)
                    i64.const {})
            )"#,
            (2048_u64 << 32) | reply.len() as u64,
        ))
        .unwrap();
        let manifest = serde_json::json!({
            "id": id,
            "name": "Dev Hub Fixture",
            "version": version,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": perms,
        });
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("plugin.wasm"), wasm).unwrap();
    }

    fn wait_notice<T>(
        client: &Client,
        timeout: Duration,
        mut pred: impl FnMut(Notice) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            for notice in client.poll_bounded(32, 64) {
                if let Some(found) = pred(notice) {
                    return found;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for expected notice");
    }

    #[test]
    fn hub_dev_review_hot_reload_escalation_and_uninstall_lifecycle() {
        let root = std::env::temp_dir().join(format!(
            "iris-dev-hub-{}-{}",
            std::process::id(),
            super::super::super::instance::next_id().unwrap()
        ));
        let dev_dir = root.join("dev-src");
        let resources = Resources::new().unwrap();
        let installer = Installer::new(root.join("plugins"), resources.ledger.clone());
        let setup = Setup {
            resources,
            state_directory: root.join("state"),
            temporary_directory: root.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        };
        let hub = Hub::new(Config {
            bootstrap: None,
            installer,
            runtime: setup,
            disabled: BTreeSet::new(),
        })
        .unwrap();
        let (client, _rx) = hub.open_window(Generation::default(), None).unwrap();

        // 1. First load goes through Host Permission Review.
        write_dev_dir(&dev_dir, "vendor.live", "0.1.0", &["notifications"], "v1");
        let review_id = client.dev_review_path(dev_dir.clone()).unwrap();
        let summary = wait_notice(&client, Duration::from_secs(10), |n| match n {
            Notice::Review(r) if r.id == review_id => Some(r),
            _ => None,
        });
        assert_eq!(summary.manifest.id, "vendor.live");
        assert!(client.dev_source_path("vendor.live").is_none());

        client
            .approve(
                review_id,
                BTreeSet::from([Capability::Notifications]),
                false,
            )
            .unwrap();
        let first = wait_notice(&client, Duration::from_secs(10), |n| match n {
            Notice::Installed(rec) if rec.plugin_id == "vendor.live" => Some(rec),
            _ => None,
        });
        assert_eq!(
            client.dev_source_path("vendor.live").as_deref(),
            Some(dev_dir.as_path())
        );

        // 2. Same-grant dev reload hot-swaps in place keeping installation_id.
        write_dev_dir(&dev_dir, "vendor.live", "0.1.0", &["notifications"], "v2");
        client.dev_reload("vendor.live", None).unwrap();
        let reloaded = wait_notice(&client, Duration::from_secs(10), |n| match n {
            Notice::Installed(rec) if rec.plugin_id == "vendor.live" => Some(rec),
            _ => None,
        });
        assert_eq!(reloaded.installation_id, first.installation_id);
        assert_ne!(reloaded.digest, first.digest);

        // 3. Permission expansion escalates to Review instead of silent reload.
        write_dev_dir(
            &dev_dir,
            "vendor.live",
            "0.2.0",
            &["notifications", "secrets"],
            "v3",
        );
        client.dev_reload("vendor.live", None).unwrap();
        let escalated = wait_notice(&client, Duration::from_secs(10), |n| match n {
            Notice::Review(r) if r.manifest.id == "vendor.live" => Some(r),
            _ => None,
        });
        assert_eq!(escalated.manifest.version, "0.2.0");
        client.dismiss_review(escalated.id).unwrap();

        // 4. Uninstall clears in-memory dev_sources.
        client
            .uninstall("vendor.live", &reloaded.installation_id, false)
            .unwrap();
        wait_notice(&client, Duration::from_secs(10), |n| match n {
            Notice::Uninstalled(id) if id == "vendor.live" => Some(()),
            _ => None,
        });
        assert!(client.dev_source_path("vendor.live").is_none());

        client.shutdown();
        drop(client);
        drop(hub);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dev_reload_cancels_in_flight_source_requests_and_uninstall_drops_late_applied_results() {
        use crate::installation::DevReloadDecision;
        use crate::requests::BrowseTarget;

        let root = std::env::temp_dir().join(format!(
            "iris-dev-hub-req-{}-{}",
            std::process::id(),
            super::super::super::instance::next_id().unwrap()
        ));
        let dev_dir = root.join("dev-src");
        let resources = Resources::new().unwrap();
        let installer = Installer::new(root.join("plugins"), resources.ledger.clone());
        let setup = Setup {
            resources: resources.clone(),
            state_directory: root.join("state"),
            temporary_directory: root.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        };

        // Plugin registers a media source on Init and returns empty ok for browse (leaving
        // the SourceBrowse request pending until reload cancels it).
        let write_source_dev = |version: &str, marker: &str| {
            let init_reply = format!(
                r#"{{"ok":[{{"command":"set_sources","sources":[{{"id":"src","name":"{marker}","subtitle":null,"icon":null,"badge":null,"auth_command_id":null}}]}}]}}"#
            );
            let init_esc = init_reply
                .bytes()
                .map(|b| format!("\\{b:02x}"))
                .collect::<String>();
            let wasm = wat::parse_str(format!(
                r#"(module
                    (memory (export "memory") 4 8)
                    (data (i32.const 2048) "{init_esc}")
                    (data (i32.const 6144) "\7b\22ok\22:[]\7d")
                    (func (export "iris_abi_version") (result i32) i32.const 2)
                    (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
                    (func (export "iris_dealloc") (param i32 i32))
                    (func $has4 (param $ptr i32) (param $len i32) (param $needle i32) (result i32)
                        (local $i i32)
                        (block $end (loop $scan
                            local.get $i i32.const 4 i32.add local.get $len i32.gt_u br_if $end
                            local.get $ptr local.get $i i32.add i32.load align=1 local.get $needle i32.eq
                            if i32.const 1 return end
                            local.get $i i32.const 1 i32.add local.set $i br $scan))
                        i32.const 0)
                    (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                        local.get $ptr local.get $len i32.const {init_tag} call $has4
                        if (result i64) i64.const {init_packed} else i64.const {ok_packed} end)
                )"#,
                init_tag = i32::from_le_bytes(*b"init"),
                init_packed = (2048_u64 << 32) | init_reply.len() as u64,
                ok_packed = (6144_u64 << 32) | 9,
            ))
            .unwrap();
            let manifest = serde_json::json!({
                "id": "vendor.src",
                "name": "Dev Source Fixture",
                "version": version,
                "api_version": iris_api::PLUGIN_API_VERSION,
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.wasm",
                "permissions": ["media_source"],
            });
            std::fs::create_dir_all(&dev_dir).unwrap();
            std::fs::write(
                dev_dir.join("plugin.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            std::fs::write(dev_dir.join("plugin.wasm"), wasm).unwrap();
        };

        let hub = Hub::new(Config {
            bootstrap: None,
            installer: installer.clone(),
            runtime: setup.clone(),
            disabled: BTreeSet::new(),
        })
        .unwrap();
        let (client, _rx) = hub.open_window(Generation::default(), None).unwrap();

        write_source_dev("0.1.0", "v1");
        let review_id = client.dev_review_path(dev_dir.clone()).unwrap();
        wait_notice(&client, Duration::from_secs(10), |n| match n {
            Notice::Review(r) if r.id == review_id => Some(()),
            _ => None,
        });
        client
            .approve(review_id, BTreeSet::from([Capability::MediaSource]), false)
            .unwrap();
        let installed = wait_notice(&client, Duration::from_secs(10), |n| match n {
            Notice::Installed(rec) if rec.plugin_id == "vendor.src" => Some(rec),
            _ => None,
        });
        client.activate_plugin("vendor.src", true).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if client.is_ready("vendor.src")
                && client
                    .catalog()
                    .plugins
                    .iter()
                    .any(|p| p.id == "vendor.src" && p.sources.is_some())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(client.is_ready("vendor.src"));

        // Start a SourceBrowse that stays pending in the plugin.
        let (_view, req_id) = client
            .browse(
                "vendor.src",
                BrowseTarget {
                    source: "src".into(),
                    folder: None,
                    query: None,
                    filters: Default::default(),
                },
            )
            .unwrap();

        // Trigger dev hot-reload (preserving installation_id) -> pending request must be
        // cancelled/failed instead of orphaned.
        write_source_dev("0.1.1", "v2");
        client.dev_reload("vendor.src", None).unwrap();
        let mut saw_cancelled = false;
        let mut saw_installed = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !(saw_cancelled && saw_installed) {
            for notice in client.poll_bounded(32, 64) {
                match notice {
                    Notice::Error {
                        plugin: Some(p),
                        request: Some(r),
                        code: ErrorCode::Cancelled,
                        ..
                    } if p == "vendor.src" && r == req_id => {
                        saw_cancelled = true;
                    }
                    Notice::Installed(rec) if rec.plugin_id == "vendor.src" => {
                        assert_eq!(rec.installation_id, installed.installation_id);
                        saw_installed = true;
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            saw_cancelled,
            "dev hot-reload must fail in-flight SourceBrowse requests with Cancelled"
        );
        assert!(saw_installed);

        // Verify a late DevReloaded(Applied) or GithubUpgraded(Applied) after Uninstall
        // does not resurrect a phantom plugin or dev_source entry.
        client.shutdown();
        drop(client);
        drop(hub);

        let lease = resources
            .ledger
            .reserve("host-coordinator", &[(Resource::HostBytes, 32 << 20)])
            .unwrap();
        let shared = Arc::new(super::super::Shared {
            gate: std::sync::Mutex::new(super::super::Gate {
                diagnostics: resources.diagnostics.clone(),
                ..super::super::Gate::default()
            }),
            changed: std::sync::Condvar::new(),
            catalog: std::sync::Mutex::new(Arc::new(Catalog {
                revision: 0,
                plugins: Vec::new(),
            })),
            ledger: resources.ledger.clone(),
            assets: crate::package::AssetStore::default(),
            subtitle_transfers: crate::subtitle_transfer::SubtitleTransferRegistry::default(),
            _lease: lease,
        });
        let mut worker = super::Worker::new(
            shared,
            Config {
                bootstrap: None,
                installer,
                runtime: setup,
                disabled: BTreeSet::new(),
            },
        )
        .unwrap();
        let late_job_id = Id(super::super::super::instance::next_id().unwrap());
        let cancel_token = iris_base::rt::CancelToken::new();
        worker.upgrade_jobs.insert(
            late_job_id,
            super::PendingUpgrade {
                plugin_id: Some("vendor.src".into()),
                github_repo: None,
                cancel: cancel_token.clone(),
            },
        );
        worker.cancel_upgrade_jobs("vendor.src");
        assert!(cancel_token.is_cancelled());
        worker.on_dev_reloaded(
            late_job_id,
            Id(1),
            "vendor.src",
            dev_dir.clone(),
            Ok((
                DevReloadDecision::Applied {
                    installed: Box::new(installed.clone()),
                    version: "0.1.2".into(),
                },
                None,
            )),
        );
        assert!(
            !worker.plugins.contains_key("vendor.src"),
            "late DevReloaded(Applied) after uninstall must not resurrect plugin"
        );
        assert!(worker.get_dev_source("vendor.src").is_none());

        let late_gh_job_id = Id(super::super::super::instance::next_id().unwrap());
        worker.on_github_upgraded(
            late_gh_job_id,
            Id(1),
            true,
            Ok((
                crate::installation::GithubUpgradeDecision::Applied {
                    installed: Box::new(installed),
                    version: "0.1.3".into(),
                },
                None,
            )),
        );
        assert!(
            !worker.plugins.contains_key("vendor.src"),
            "late GithubUpgraded(Applied) after uninstall must not resurrect plugin"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
