//! Coordinator worker operations for GitHub plugin package review, silent
//! same-origin upgrade with capability/network escalation gating, and policy updates.

use std::sync::Arc;
use std::time::Duration;

use iris_api::v2::{ErrorCode, Id, Manifest};
use iris_base::rt::{CancelToken, Deadline};

use super::{
    Notice, PluginStatus, ReviewSummary,
    jobs::{Work, guarded},
    worker::{PendingReview, Plugin, Worker},
};
use crate::{
    github::GithubSourceRecord,
    installation::{GithubUpgradeDecision, Installed, Review},
    ledger::Resource,
    package::PACKAGE_LIMIT,
};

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
            result: guarded(|| {
                Review::from_github(bytes, github, &installer, &resources, &worker_cancel)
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
        let cancel = CancelToken::new();
        self.submit(true, "github-upgrade", move || Work::GithubUpgraded {
            window,
            manual,
            result: guarded(|| {
                let decision = installer
                    .apply_or_review_github_upgrade(bytes, github, manual, &resources, &cancel)?;
                let manifest = match &decision {
                    GithubUpgradeDecision::Applied { installed, .. } => {
                        installer.read_prior_manifest(installed).map(Arc::new)
                    }
                    _ => None,
                };
                Ok((decision, manifest))
            }),
        })
    }

    pub(crate) fn on_github_upgraded(
        &mut self,
        window: Id,
        manual: bool,
        result: Result<(GithubUpgradeDecision, Option<Arc<Manifest>>), ErrorCode>,
    ) {
        match result {
            Ok((GithubUpgradeDecision::UpToDate, _)) => {}
            Ok((GithubUpgradeDecision::Applied { installed, version }, manifest)) => {
                let installed = *installed;
                self.github_reviews.remove(&installed.plugin_id);
                let enabled = !self.config.disabled.contains(&installed.plugin_id);
                if let Some(state) = self.plugins.get_mut(&installed.plugin_id) {
                    state.stop();
                    if let Some(control) = state.control.take()
                        && !control.is_quiescent()
                    {
                        self.retiring.push(control);
                    }
                    state.record = Ok(installed.clone());
                    state.manifest = manifest;
                    state.enabled = enabled;
                    state.failure = None;
                    state.restart = enabled;
                } else {
                    self.plugins.insert(
                        installed.plugin_id.clone(),
                        Plugin {
                            record: Ok(installed.clone()),
                            manifest,
                            enabled,
                            status: if enabled {
                                PluginStatus::Dormant
                            } else {
                                PluginStatus::Disabled
                            },
                            failure: None,
                            binding: None,
                            sources: None,
                            control: None,
                            loading: None,
                            restart: enabled,
                            attached: None,
                            preparing: None,
                        },
                    );
                }
                self.dirty = true;
                if let Some(win) = self.active_window(window) {
                    let _ = win.inbox.push(Notice::GithubUpdated {
                        installed,
                        version,
                        manual,
                    });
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
                self.github_reviews.insert(plugin_id.clone(), *review);
                if let Some(win) = self.active_window(window) {
                    let _ = win.inbox.push(Notice::GithubEscalated {
                        plugin_id: plugin_id.clone(),
                        version,
                        new_permissions,
                        network_changed,
                        prior_manifest_unavailable,
                    });
                }
                if manual {
                    let _ = self.open_github_review(window, &plugin_id);
                }
            }
            Err(error) => {
                if error == ErrorCode::Cancelled && !manual {
                    log::info!(
                        "GitHub automatic update cancelled (policy changed or task cancelled)"
                    );
                } else {
                    log::warn!("GitHub update execution failed: {error:?}");
                    self.error(window, None, None, error, None);
                }
            }
        }
    }

    pub(crate) fn open_github_review(
        &mut self,
        window: Id,
        plugin_id: &str,
    ) -> Result<(), ErrorCode> {
        if self.review_slots.len() >= 2 {
            return Err(ErrorCode::Backpressure);
        }
        let Some(win) = self.active_window(window) else {
            return Err(ErrorCode::Cancelled);
        };
        let inbox = win.inbox.clone();
        let Some(mut review) = self.github_reviews.remove(plugin_id) else {
            return Err(ErrorCode::StaleHandle);
        };
        let id = match super::super::instance::next_id().map(Id) {
            Ok(id) => id,
            Err(err) => {
                self.github_reviews.insert(plugin_id.to_owned(), review);
                return Err(err);
            }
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
        match summary.and_then(|summary| inbox.push(Notice::Review(summary))) {
            Ok(()) => {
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
            Err(err) => {
                self.github_reviews.insert(plugin_id.to_owned(), review);
                Err(err)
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
                if let Some(win) = self.active_window(window) {
                    let _ = win.inbox.push(Notice::GithubPolicyUpdated(updated));
                }
            }
            Err(error) => self.error(window, Some(plugin.to_owned()), None, error, None),
        }
    }
}
