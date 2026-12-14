//! Coordinator worker operations for GitHub plugin package review, silent
//! same-origin upgrade with capability/network escalation gating, and policy updates.

use std::sync::Arc;
use std::time::Duration;

use iris_api::v2::{ErrorCode, Id};
use iris_base::rt::{CancelToken, Deadline};

use super::{
    Notice, PluginStatus, ReviewSummary, RuntimeState,
    jobs::{DecisionResult, Work, guarded, guarded_detailed},
    worker::{PendingReview, PendingUpgrade, Worker},
};
use crate::{
    github::GithubSourceRecord,
    installation::{GithubUpgradeDecision, Installed, Review, SourceSummaryStore},
    ledger::Resource,
    package::PACKAGE_LIMIT,
};
use std::collections::BTreeMap;

impl Worker {
    pub(crate) fn review_github(
        &mut self,
        window: Id,
        id: Id,
        bytes: Vec<u8>,
        github: GithubSourceRecord,
    ) -> Result<(), ErrorCode> {
        if bytes.len() > PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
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
        self.submit(true, "review-github", move || Work::Reviewed {
            id,
            result: guarded_detailed(|| {
                Review::from_github_detailed(bytes, github, &installer, &resources, &worker_cancel)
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

    pub(crate) fn submit_github_upgrade(
        &mut self,
        window: Id,
        bytes: Vec<u8>,
        github: GithubSourceRecord,
        manual: bool,
    ) -> Result<(), ErrorCode> {
        if bytes.len() > PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let installer = self.config.installer.clone();
        let resources = self.config.runtime.resources.clone();
        let job_id = Id(super::super::instance::next_id()?);
        let cancel = CancelToken::new();
        let job_cancel = cancel.clone();
        let repo_key = (
            github.owner.to_ascii_lowercase(),
            github.repo.to_ascii_lowercase(),
        );
        self.submit(true, "github-upgrade", move || Work::GithubUpgraded {
            job_id,
            window,
            manual,
            result: guarded_detailed(|| {
                let decision = installer.apply_or_review_github_upgrade_detailed(
                    bytes,
                    github,
                    manual,
                    &resources,
                    &job_cancel,
                )?;
                let meta = match &decision {
                    GithubUpgradeDecision::Applied { installed, .. } => {
                        installer.read_package_meta(installed, None)
                    }
                    _ => None,
                };
                Ok((decision, meta))
            }),
        })?;
        self.upgrade_jobs.insert(
            job_id,
            PendingUpgrade {
                plugin_id: None,
                github_repo: Some(repo_key),
                cancel,
            },
        );
        Ok(())
    }

    pub(crate) fn on_github_upgraded(
        &mut self,
        job_id: Id,
        window: Id,
        manual: bool,
        result: DecisionResult<GithubUpgradeDecision>,
    ) {
        let cancelled = self
            .upgrade_jobs
            .remove(&job_id)
            .is_some_and(|job| job.cancel.is_cancelled());
        match result {
            Ok((GithubUpgradeDecision::UpToDate, _)) => {}
            Ok((GithubUpgradeDecision::Applied { installed, version }, meta)) => {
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
                let enabled = !self.config.disabled.contains(&installed.plugin_id);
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
                state.enabled = enabled;
                state.failure = None;
                state.fault_suspended = false;
                state.consecutive_init_failures = 0;
                state.last_fault_error = None;
                state.runtime_auto_paused = false;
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
                if let Some(win) = self.active_window(window)
                    && let Err(err) = win.inbox.push(Notice::GithubUpdated {
                        installed,
                        version,
                        manual,
                    })
                {
                    log::warn!("failed to deliver GithubUpdated notice: {err:?}");
                }
            }
            Ok((
                GithubUpgradeDecision::Escalated {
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
                let presented = if let Some(review) = review {
                    match self.present_github_review(window, *review) {
                        Ok(()) => true,
                        Err(err) => {
                            self.error(window, Some(plugin_id.clone()), None, err, None);
                            false
                        }
                    }
                } else {
                    false
                };
                if !presented
                    && let Some(win) = self.active_window(window)
                    && let Err(err) = win.inbox.push(Notice::GithubEscalated {
                        plugin_id,
                        version,
                        new_permissions,
                        network_changed,
                        prior_manifest_unavailable,
                    })
                {
                    log::warn!("failed to deliver GithubEscalated notice: {err:?}");
                }
            }
            Err((error, message)) => {
                if error == ErrorCode::Cancelled && (!manual || cancelled) {
                    log::info!(
                        "GitHub update cancelled (policy changed, uninstalled, or task cancelled)"
                    );
                } else {
                    log::warn!("GitHub update execution failed: {error:?}");
                    self.error(window, None, None, error, message);
                }
            }
        }
    }

    fn present_github_review(&mut self, window: Id, mut review: Review) -> Result<(), ErrorCode> {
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
        Ok(())
    }

    pub(crate) fn submit_github_policy(
        &mut self,
        window: Id,
        plugin: String,
        auto_update: bool,
        unpin: bool,
    ) -> Result<(), ErrorCode> {
        let installer = self.config.installer.clone();
        self.submit(false, "github-policy", move || Work::GithubPolicyUpdated {
            window,
            plugin: plugin.clone(),
            result: guarded(|| installer.update_github_policy(&plugin, auto_update, unpin)),
        })
    }

    pub(crate) fn on_github_policy_updated(
        &mut self,
        window: Id,
        plugin: &str,
        result: Result<Installed, ErrorCode>,
    ) {
        match result {
            Ok(updated) => {
                if let Some(state) = self.plugins.get_mut(plugin) {
                    state.record = Ok(updated.clone());
                    self.dirty = true;
                }
                if let Some(win) = self.active_window(window)
                    && let Err(err) = win.inbox.push(Notice::GithubPolicyUpdated(updated))
                {
                    log::warn!("failed to deliver GithubPolicyUpdated notice: {err:?}");
                }
            }
            Err(error) => self.error(window, Some(plugin.to_owned()), None, error, None),
        }
    }
}
