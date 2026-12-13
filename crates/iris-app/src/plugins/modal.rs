//! Single-owner modal submission/validation state and declarative `ViewTimer`
//! domain resolution for [`super::PluginController`].

use std::collections::BTreeMap;
use std::future::Future;

use iris_api::{ModalStatus, PluginModal, SidebarPanel};

/// Keep validation tied to the current draft without retaining a copy of secret inputs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ModalFeedback {
    #[default]
    Current,
    Edited,
    Error(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginModalState {
    owner: Option<(String, String)>,
    submitting: bool,
    feedback: ModalFeedback,
    focus_pending: bool,
}

impl PluginModalState {
    fn owns(&self, pid: &str, modal_id: &str) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|(p, m)| p == pid && m == modal_id)
    }

    pub fn begin_submit(
        &mut self,
        pid: &str,
        modal: &PluginModal,
        values: BTreeMap<String, String>,
    ) -> Option<BTreeMap<String, String>> {
        if self.is_submitting(pid, &modal.id) {
            return None;
        }
        self.owner = Some((pid.to_owned(), modal.id.clone()));
        self.submitting = true;
        self.feedback = ModalFeedback::Current;
        Some(values)
    }

    pub fn fail_submission_for(&mut self, pid: &str, message: Option<&str>) -> bool {
        if !self.submitting || self.owner.as_ref().is_none_or(|(p, _)| p != pid) {
            return false;
        }
        self.submitting = false;
        if self.feedback != ModalFeedback::Edited {
            self.feedback = message.map_or(ModalFeedback::Edited, |message| {
                ModalFeedback::Error(message.to_owned())
            });
        }
        true
    }

    pub fn error(&self) -> Option<&str> {
        match &self.feedback {
            ModalFeedback::Error(message) => Some(message),
            _ => None,
        }
    }

    pub fn status<'m>(&self, modal: &'m PluginModal) -> Option<&'m ModalStatus> {
        modal.status.as_ref().filter(|s| {
            !self.submitting && self.feedback == ModalFeedback::Current && !s.text.trim().is_empty()
        })
    }

    pub fn on_edit(&mut self) {
        self.feedback = ModalFeedback::Edited;
    }

    pub fn on_cancel(&mut self) {
        self.on_presentation(None);
    }

    pub(super) fn on_presentation(&mut self, active: Option<(&str, &PluginModal)>) {
        // A reply completes the operation, even if its rendered content did not
        // change. Editing during the request invalidates the result for this draft.
        self.submitting = false;
        if let Some((pid, modal)) = active {
            if !self.owns(pid, &modal.id) {
                self.owner = Some((pid.to_owned(), modal.id.clone()));
                self.feedback = ModalFeedback::Current;
            } else if self.feedback != ModalFeedback::Edited {
                self.feedback = ModalFeedback::Current;
            }
        } else {
            self.owner = None;
            self.feedback = ModalFeedback::Current;
        }
        self.focus_pending = true;
    }

    pub fn mark_focus_pending(&mut self) {
        self.focus_pending = true;
    }

    pub fn focus_pending(&self) -> bool {
        self.focus_pending
    }

    pub fn take_focus_pending(&mut self) -> bool {
        std::mem::take(&mut self.focus_pending)
    }

    pub fn is_submitting(&self, pid: &str, modal_id: &str) -> bool {
        self.submitting && self.owns(pid, modal_id)
    }
}

/// Identifies a declarative `ViewTimer` slot owned by an active modal or sidebar panel.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ViewTimerSlot {
    Modal(String),
    Sidebar(String),
}

pub(super) fn clamp_timer_interval_ms(interval_ms: u32) -> u32 {
    interval_ms.clamp(250, 300_000)
}

pub(super) fn resolve_modal_timer(
    has_host_consent: bool,
    active_modal: Option<(&str, &PluginModal)>,
) -> Option<(String, String, u32)> {
    if has_host_consent {
        return None;
    }
    let (pid, modal) = active_modal?;
    let timer = modal.timer.as_ref()?;
    if timer.action_id.is_empty() {
        return None;
    }
    Some((
        pid.to_owned(),
        timer.action_id.clone(),
        clamp_timer_interval_ms(timer.interval_ms),
    ))
}

pub(super) fn resolve_sidebar_timers(
    has_host_consent: bool,
    active_modal: Option<(&str, &PluginModal)>,
    sidebar_panels: &[(&str, &SidebarPanel)],
) -> Vec<(String, String, u32)> {
    if has_host_consent {
        return Vec::new();
    }
    let modal_action = active_modal.and_then(|(pid, modal)| {
        modal
            .timer
            .as_ref()
            .filter(|t| !t.action_id.is_empty())
            .map(|t| (pid, t.action_id.as_str()))
    });
    let mut out = Vec::new();
    for &(pid, panel) in sidebar_panels {
        if let Some(timer) = &panel.timer
            && !timer.action_id.is_empty()
            && modal_action != Some((pid, timer.action_id.as_str()))
        {
            out.push((
                pid.to_owned(),
                timer.action_id.clone(),
                clamp_timer_interval_ms(timer.interval_ms),
            ));
        }
    }
    out
}

/// Runs a periodic `ViewTimer` loop until `tick()` returns `false` or the future is dropped.
pub async fn run_view_timer<F: Future<Output = ()>>(
    mut wait: impl FnMut() -> F,
    mut tick: impl FnMut() -> bool,
) {
    loop {
        wait().await;
        if !tick() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use iris_api::PluginModal;

    use super::PluginModalState;

    fn sample_modal(id: &str) -> PluginModal {
        PluginModal {
            id: id.into(),
            title: "Connect".into(),
            subtitle: None,
            submit_label: None,
            cancel_label: None,
            secondary_actions: Vec::new(),
            status: None,
            widgets: Vec::new(),
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        }
    }

    #[test]
    fn draft_changes_hide_prior_and_in_flight_status_until_resubmitted() {
        let mut state = PluginModalState::default();
        let mut modal = sample_modal("login");
        modal.status = Some(iris_api::ModalStatus {
            text: "Online".into(),
            color: None,
        });
        let active = Some(("demo", &modal));
        state.on_presentation(active);
        assert!(state.status(&modal).is_some());
        state.on_edit();
        assert!(state.status(&modal).is_none());
        assert!(
            state
                .begin_submit("demo", &modal, BTreeMap::new())
                .is_some()
        );
        assert!(state.fail_submission_for("demo", Some("invalid host")));
        assert_eq!(state.error(), Some("invalid host"));
        state.on_edit();
        assert_eq!(state.error(), None);
        assert!(state.status(&modal).is_none());
        assert!(
            state
                .begin_submit("demo", &modal, BTreeMap::new())
                .is_some()
        );
        assert!(state.status(&modal).is_none());
        state.on_edit();
        state.on_presentation(active);
        assert!(!state.is_submitting("demo", "login"));
        assert!(state.status(&modal).is_none());
        assert!(
            state
                .begin_submit("demo", &modal, BTreeMap::new())
                .is_some()
        );
        state.on_presentation(active);
        assert!(state.status(&modal).is_some());
        state.on_edit();
        state.on_presentation(Some(("other", &modal)));
        assert!(state.status(&modal).is_some());
    }

    #[test]
    fn editing_preserves_in_flight_submitting_lock() {
        let mut state = PluginModalState::default();
        let modal = sample_modal("login");
        let values = BTreeMap::from([("host".into(), "https://example.com".into())]);
        assert_eq!(
            state.begin_submit("webdav", &modal, values.clone()),
            Some(values.clone())
        );
        assert!(state.is_submitting("webdav", "login"));
        // Duplicate submit while in flight is blocked.
        assert_eq!(state.begin_submit("webdav", &modal, values.clone()), None);

        // Editing invalidates feedback but keeps the single-flight lock intact.
        state.on_edit();
        assert_eq!(state.error(), None);
        assert!(state.is_submitting("webdav", "login"));
        assert_eq!(state.begin_submit("webdav", &modal, values), None);
        assert!(state.fail_submission_for("webdav", Some("outdated failure")));
        assert!(state.error().is_none());
        assert!(!state.is_submitting("webdav", "login"));

        // Full reset clears both error and submitting.
        let _ = state.begin_submit("webdav", &modal, BTreeMap::new());
        assert!(state.fail_submission_for("webdav", Some("failed")));
        state.on_cancel();
        assert_eq!(state.error(), None);
        assert!(!state.is_submitting("webdav", "login"));
    }
}
