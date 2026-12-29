//! Host-owned package installation review and dynamic Origin authorization state
//! for [`super::PluginController`].

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iris_api::v2::{ErrorCode, Generation, Id};
use iris_plugin_host::{OriginSummary, ReviewSummary, WindowSession};

use super::modal::PluginModalState;
use super::ports::PluginBatchOutcome;

/// Maximum duration an unapproved package installation review remains open before auto-dismissal.
pub const REVIEW_EXPIRY: Duration = Duration::from_secs(300);

pub(super) struct ActiveReview {
    pub selected: BTreeSet<String>,
    pub summary: Arc<ReviewSummary>,
    pub created_at: Instant,
    pub keep_identity: bool,
}

pub(super) struct ActiveOrigin {
    pub summary: Arc<OriginSummary>,
    pub insecure_auth: bool,
}

#[derive(Default)]
pub(super) struct HostConsentState {
    pub review: Option<ActiveReview>,
    pub origin: Option<ActiveOrigin>,
    pub consent_busy: BTreeSet<Id>,
}

impl HostConsentState {
    pub fn has_active(&self) -> bool {
        self.review.is_some() || self.origin.is_some()
    }

    pub fn active_id(&self) -> Option<Id> {
        self.origin
            .as_ref()
            .map(|o| o.summary.id)
            .or_else(|| self.review.as_ref().map(|r| r.summary.id))
    }

    pub fn is_busy(&self, id: Id) -> bool {
        self.consent_busy.contains(&id)
    }

    pub fn insecure_auth(&self) -> bool {
        self.origin.as_ref().is_some_and(|o| o.insecure_auth)
    }

    pub fn keep_identity(&self) -> bool {
        self.review.as_ref().is_some_and(|r| r.keep_identity)
    }

    pub fn toggle_insecure_auth(&mut self, origin_id: Id) -> bool {
        if self.active_id() != Some(origin_id) || self.is_busy(origin_id) {
            return false;
        }
        let Some(origin) = self.origin.as_mut().filter(|o| o.summary.id == origin_id) else {
            return false;
        };
        if !origin.summary.plaintext || !origin.summary.binding.is_live() {
            return false;
        }
        origin.insecure_auth = !origin.insecure_auth;
        true
    }

    pub fn toggle_keep_identity(&mut self, review_id: Id) -> bool {
        if self.active_id() != Some(review_id) || self.is_busy(review_id) {
            return false;
        }
        let Some(review) = self.review.as_mut().filter(|r| r.summary.id == review_id) else {
            return false;
        };
        if review.summary.bundled_upgrade
            || (review.summary.previous.is_none() && review.summary.archived.is_none())
        {
            return false;
        }
        review.keep_identity = !review.keep_identity;
        true
    }

    pub fn review_package(
        window: &WindowSession,
        path: PathBuf,
        locale: iris_core::locale::UiLocale,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if path
            .extension()
            .is_none_or(|e| !e.eq_ignore_ascii_case("irisplugin"))
        {
            out.push_toast(
                locale.pick(
                    "请选择 .irisplugin 插件包",
                    "Please choose an .irisplugin package",
                ),
                false,
            );
            return out;
        }
        match window.review_package(path) {
            Ok(_) => out.push_toast(
                locale.pick("正在验证插件包…", "Verifying plugin package…"),
                false,
            ),
            Err(error) => {
                log::warn!("plugin review rejected: {error:?}");
                let prefix = locale.pick("无法审核插件包", "Cannot review plugin package");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(locale, error)
                    ),
                    true,
                );
            }
        }
        out
    }

    pub fn accept_review(
        &mut self,
        window: &WindowSession,
        review: Arc<ReviewSummary>,
        now: Instant,
    ) -> PluginBatchOutcome {
        // A comparison and any inheritance must refer to this exact package ID.
        if review
            .previous
            .as_ref()
            .is_some_and(|p| p.plugin_id != review.manifest.id)
            || review
                .archived
                .as_ref()
                .is_some_and(|p| p.plugin_id != review.manifest.id)
        {
            let _ = window.dismiss_review(review.id);
            log::warn!("rejected package review with a mismatched identity");
            return PluginBatchOutcome::default();
        }
        let keep_identity = review.bundled_upgrade
            || match (
                review.github.as_ref(),
                review.previous.as_ref().and_then(|p| p.github.as_deref()),
            ) {
                (Some(cand), Some(prev)) => {
                    cand.owner.eq_ignore_ascii_case(&prev.owner)
                        && cand.repo.eq_ignore_ascii_case(&prev.repo)
                }
                _ => false,
            };
        let new_id = review.id;
        let selected = review
            .manifest
            .dependencies
            .iter()
            // Upgrading a main plugin must not opt in to newly introduced dependencies.
            .filter(|_| review.previous.is_none())
            .filter(|dep| {
                let info = window.list().iter().find(|i| i.id == dep.id);
                let state = super::dependency_status(dep, info);
                state == super::DependencyStatus::Disabled
                    || (dep.github_spec.is_some()
                        && matches!(
                            state,
                            super::DependencyStatus::Missing
                                | super::DependencyStatus::Outdated { pinned: false }
                        ))
            })
            .map(|d| d.id.clone())
            .collect();
        if let Some(old) = self.review.replace(ActiveReview {
            selected,
            summary: review,
            created_at: now,
            keep_identity,
        }) {
            let _ = window.dismiss_review(old.summary.id);
            self.consent_busy.remove(&old.summary.id);
        }
        self.consent_busy.remove(&new_id);
        let mut out = PluginBatchOutcome::default();
        out.domain.consent_changed = true;
        out.domain.close_overlays = true;
        out
    }

    pub fn accept_origin(
        &mut self,
        window: &WindowSession,
        origin: Arc<OriginSummary>,
    ) -> PluginBatchOutcome {
        let new_id = origin.id;
        if let Some(old) = self.origin.replace(ActiveOrigin {
            summary: origin,
            insecure_auth: false,
        }) {
            let _ = window.confirm_origin(old.summary.id, false, false);
            self.consent_busy.remove(&old.summary.id);
        }
        self.consent_busy.remove(&new_id);
        let mut out = PluginBatchOutcome::default();
        out.domain.consent_changed = true;
        out.domain.close_overlays = true;
        out
    }

    fn restore_modal_focus(&self, has_active_modal: bool, modal: &mut PluginModalState) -> bool {
        if !self.has_active() && has_active_modal {
            modal.mark_focus_pending();
            return true;
        }
        false
    }

    pub fn close_origin(
        &mut self,
        id: Id,
        has_active_modal: bool,
        modal: &mut PluginModalState,
    ) -> PluginBatchOutcome {
        self.consent_busy.remove(&id);
        let mut out = PluginBatchOutcome::default();
        if self.origin.as_ref().is_some_and(|o| o.summary.id == id) {
            self.origin = None;
            out.domain.consent_changed = true;
            out.domain.modal_changed |= self.restore_modal_focus(has_active_modal, modal);
        }
        out
    }

    pub fn on_installed(
        &mut self,
        plugin_id: &str,
        digest: [u8; 32],
        display_name: &str,
        has_active_modal: bool,
        modal: &mut PluginModalState,
        locale: iris_core::locale::UiLocale,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if self
            .review
            .as_ref()
            .is_some_and(|r| r.summary.manifest.id == plugin_id && r.summary.digest == digest)
        {
            if let Some(old) = self.review.take() {
                self.consent_busy.remove(&old.summary.id);
            }
            out.domain.consent_changed = true;
            out.domain.modal_changed |= self.restore_modal_focus(has_active_modal, modal);
        }
        let msg = match locale {
            iris_core::locale::UiLocale::ZhHans => format!("已安装 {display_name}"),
            iris_core::locale::UiLocale::En => format!("Installed {display_name}"),
        };
        out.push_toast(msg, false);
        out
    }

    /// Returns `(consent_changed, modal_changed)` so callers propagate `modal_changed`
    /// whenever dismissing a review restores focus to an underlying plugin modal.
    pub fn on_request_error(
        &mut self,
        id: Id,
        code: ErrorCode,
        has_active_modal: bool,
        modal: &mut PluginModalState,
    ) -> (bool, bool) {
        let mut consent_changed = self.consent_busy.remove(&id);
        let mut modal_changed = false;
        if code != ErrorCode::Backpressure
            && self.review.as_ref().is_some_and(|r| r.summary.id == id)
        {
            self.review = None;
            consent_changed = true;
            modal_changed = self.restore_modal_focus(has_active_modal, modal);
        }
        (consent_changed, modal_changed)
    }

    pub fn cancel_front(
        &mut self,
        window: &WindowSession,
        has_active_modal: bool,
        modal: &mut PluginModalState,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if let Some(origin) = self.origin.take() {
            let _ = window.confirm_origin(origin.summary.id, false, false);
            self.consent_busy.remove(&origin.summary.id);
            out.domain.consent_changed = true;
        } else if let Some(review) = self.review.take() {
            let _ = window.dismiss_review(review.summary.id);
            self.consent_busy.remove(&review.summary.id);
            out.domain.consent_changed = true;
        }
        out.domain.modal_changed |= self.restore_modal_focus(has_active_modal, modal);
        out
    }

    pub fn approve_front(
        &mut self,
        window: &WindowSession,
        locale: iris_core::locale::UiLocale,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let (target_id, result) = if let Some(origin) = &self.origin {
            if self.is_busy(origin.summary.id) {
                return out;
            }
            if !origin.summary.binding.is_live()
                || origin.summary.generation.context != window.generation().context
                || (origin.insecure_auth && !origin.summary.plaintext)
            {
                let _ = window.confirm_origin(origin.summary.id, false, false);
                self.origin = None;
                out.domain.consent_changed = true;
                return out;
            }
            (
                origin.summary.id,
                window.confirm_origin(origin.summary.id, true, origin.insecure_auth),
            )
        } else if let Some(review) = &self.review {
            if self.is_busy(review.summary.id) {
                return out;
            }
            // An input can arrive after expiry but before the next lifetime sweep.
            if review.created_at.elapsed() >= REVIEW_EXPIRY {
                let _ = window.dismiss_review(review.summary.id);
                self.review = None;
                out.domain.consent_changed = true;
                out.push_toast(
                    locale.pick(
                        "授权已过期，请重新打开插件包",
                        "Review expired. Reopen the package.",
                    ),
                    true,
                );
                return out;
            }
            (
                review.summary.id,
                window.approve_review(
                    review.summary.id,
                    review
                        .summary
                        .manifest
                        .permissions
                        .iter()
                        .copied()
                        .collect(),
                    review.keep_identity,
                ),
            )
        } else {
            return out;
        };
        match result {
            Ok(()) => {
                self.consent_busy.insert(target_id);
                out.domain.consent_changed = true;
            }
            Err(error) => {
                log::warn!("host consent submit failed: {error:?}");
                out.domain.consent_changed = true;
                let prefix = locale.pick("授权未提交", "Authorization not submitted");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(locale, error)
                    ),
                    true,
                );
            }
        }
        out
    }

    pub fn reconcile(
        &mut self,
        window: &WindowSession,
        current_gen: Generation,
        has_active_modal: bool,
        modal: &mut PluginModalState,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if let Some(review_id) = self.review.as_ref().and_then(|review| {
            (!self.consent_busy.contains(&review.summary.id)
                && now.saturating_duration_since(review.created_at) >= REVIEW_EXPIRY)
                .then_some(review.summary.id)
        }) {
            let _ = window.dismiss_review(review_id);
            self.review = None;
            out.domain.consent_changed = true;
            out.domain.modal_changed |= self.restore_modal_focus(has_active_modal, modal);
        }
        if self.origin.as_ref().is_some_and(|o| {
            !o.summary.binding.is_live() || o.summary.generation.context != current_gen.context
        }) {
            if let Some(origin) = self.origin.take() {
                self.consent_busy.remove(&origin.summary.id);
            }
            out.domain.consent_changed = true;
            out.domain.modal_changed |= self.restore_modal_focus(has_active_modal, modal);
        }
        out
    }
}
