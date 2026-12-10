//! Dev-only (`debug_assertions` or `feature = "devtools"`) coordinator
//! operations for local plugin directory review, hot-reload, and in-memory
//! dev source tracking.
#![cfg(any(debug_assertions, feature = "devtools"))]

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, PoisonError},
    time::Duration,
};

use iris_api::v2::{ErrorCode, Id};
use iris_base::rt::{CancelToken, Deadline};

use super::{
    Client, Command, Notice, PluginStatus, ReviewSummary,
    client::ClientState,
    jobs::{DecisionResult, Work, guarded_detailed},
    worker::{PendingReview, Plugin, Worker},
};
use crate::{
    diagnostics::DiagnosticSource,
    installation::{DevReloadDecision, Review},
    ledger::Resource,
};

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
        if self.uninstalling.contains(&plugin) {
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
        let cancel = CancelToken::new();
        let job_plugin = plugin.clone();
        let job_path = target_path.clone();
        self.submit(true, "dev-reload", move || Work::DevReloaded {
            window,
            plugin: job_plugin.clone(),
            path: job_path.clone(),
            result: guarded_detailed(|| {
                let decision = installer.apply_or_review_dev_reload_detailed(
                    &job_plugin,
                    &job_path,
                    &resources,
                    &cancel,
                )?;
                let manifest = match &decision {
                    DevReloadDecision::Applied { installed, .. } => {
                        installer.read_prior_manifest(installed).map(Arc::new)
                    }
                    DevReloadDecision::Escalated { .. } => None,
                };
                Ok((decision, manifest))
            }),
        })
    }

    pub(crate) fn on_dev_reloaded(
        &mut self,
        window: Id,
        plugin: &str,
        path: PathBuf,
        result: DecisionResult<DevReloadDecision>,
    ) {
        match result {
            Ok((DevReloadDecision::Applied { installed, version }, manifest)) => {
                let installed = *installed;
                self.set_dev_source(&installed.plugin_id, Some(path));
                self.config.runtime.resources.diagnostics.record_lifecycle(
                    &installed.plugin_id,
                    &format!("开发目录热重载完成 (v{version})"),
                );
                if let Some(state) = self.plugins.get_mut(&installed.plugin_id) {
                    state.stop();
                    if let Some(control) = state.control.take()
                        && !control.is_quiescent()
                    {
                        self.retiring.push(control);
                    }
                    state.record = Ok(installed.clone());
                    state.manifest = manifest;
                    state.enabled = true;
                    state.failure = None;
                    state.restart = true;
                } else {
                    self.plugins.insert(
                        installed.plugin_id.clone(),
                        Plugin {
                            record: Ok(installed.clone()),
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
        client.uninstall("vendor.live", false).unwrap();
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
}
