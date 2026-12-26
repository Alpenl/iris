//! Coordinator worker operations for GitHub plugin package review, silent
//! same-origin upgrade with capability/network escalation gating, and policy updates.

use iris_api::v2::{ErrorCode, Id};
use iris_base::rt::CancelToken;

use super::{
    Notice,
    jobs::{DecisionResult, Work, guarded, guarded_detailed},
    worker::{PendingUpgrade, UpgradeTarget, Worker},
};
use crate::{
    github::GithubSourceRecord,
    installation::{GithubUpgradeDecision, Installed, Review},
    package::PACKAGE_LIMIT,
};

impl Worker {
    pub(crate) fn review_github(
        &mut self,
        window: Id,
        id: Id,
        bytes: Vec<u8>,
        github: Option<GithubSourceRecord>,
    ) -> Result<(), ErrorCode> {
        if bytes.len() > PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.submit_package_review(
            window,
            id,
            "review-github",
            None,
            move |installer, resources, cancel| {
                Review::from_github_detailed(bytes, github, &installer, &resources, &cancel)
            },
        )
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
                target: UpgradeTarget::GithubRepo {
                    owner: repo_key.0,
                    repo: repo_key.1,
                },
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
                if self.shutdown || cancelled || self.is_uninstalling(&installed.plugin_id) {
                    return;
                }
                if !self.apply_installed_record(&installed, meta, false) {
                    return;
                }
                self.publish();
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
                    || self.is_uninstalling(&plugin_id)
                    || !self.plugins.contains_key(&plugin_id)
                {
                    return;
                }
                let presented = if let Some(review) = review {
                    match self.present_package_review(window, *review, None) {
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

    pub(crate) fn submit_github_policy(
        &mut self,
        window: Id,
        plugin: String,
        auto_update: bool,
        unpin: bool,
    ) -> Result<(), ErrorCode> {
        let installer = self.config.installer.clone();
        let expected = self
            .plugins
            .get(&plugin)
            .filter(|state| !state.is_uninstalling())
            .and_then(|state| state.record.as_ref().ok())
            .cloned()
            .ok_or(ErrorCode::StaleHandle)?;
        self.submit(false, "github-policy", move || Work::GithubPolicyUpdated {
            window,
            plugin: plugin.clone(),
            result: guarded(|| installer.update_github_policy(&expected, auto_update, unpin)),
        })
    }

    pub(crate) fn on_github_policy_updated(
        &mut self,
        window: Id,
        plugin: &str,
        result: Result<Installed, ErrorCode>,
    ) {
        // Jobs can finish out of order or after confirmation/rollback. The
        // job snapshot identifies the source, never the active executable.
        let latest = result.and_then(|written| {
            let current = self
                .config
                .installer
                .record(plugin)?
                .ok_or(ErrorCode::StaleHandle)?;
            if !current.same_github_installation(&written) {
                return Err(ErrorCode::StaleHandle);
            }
            Ok(current)
        });
        match latest {
            Ok(current) => {
                let Some(active) = self
                    .plugins
                    .get_mut(plugin)
                    .filter(|state| !state.is_uninstalling())
                    .and_then(|state| state.record.as_mut().ok())
                else {
                    return;
                };
                if !active.same_github_installation(&current) {
                    return;
                }
                if let (Some(gh), Some(policy)) = (&mut active.github, &current.github) {
                    gh.auto_update = policy.auto_update;
                    gh.pinned_tag.clone_from(&policy.pinned_tag);
                }
                self.scan_state.invalidate_running();
                self.dirty = true;
                let notice = active.clone();
                if let Some(win) = self.active_window(window)
                    && let Err(err) = win.inbox.push(Notice::GithubPolicyUpdated(notice))
                {
                    log::warn!("failed to deliver GithubPolicyUpdated notice: {err:?}");
                }
            }
            Err(error) => self.error(window, Some(plugin.to_owned()), None, error, None),
        }
    }
}
