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
    session: Option<u64>,
    submitting: bool,
    feedback: ModalFeedback,
    focus_pending: bool,
}

impl PluginModalState {
    pub fn begin_submit(
        &mut self,
        session: u64,
        values: BTreeMap<String, String>,
    ) -> Option<BTreeMap<String, String>> {
        if self.is_submitting(session) {
            return None;
        }
        self.session = Some(session);
        self.submitting = true;
        self.feedback = ModalFeedback::Current;
        Some(values)
    }

    pub fn fail_submission_for(&mut self, session: u64, message: Option<&str>) -> bool {
        if !self.is_submitting(session) {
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

    pub(super) fn on_presentation(&mut self, active: Option<u64>) {
        // A reply completes the operation, even if its rendered content did not
        // change. Editing during the request invalidates the result for this draft.
        self.submitting = false;
        if active.is_none() || self.session != active || self.feedback != ModalFeedback::Edited {
            self.feedback = ModalFeedback::Current;
        }
        self.session = active;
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

    pub fn is_submitting(&self, session: u64) -> bool {
        self.submitting && self.session == Some(session)
    }
}

/// One timer for a live form or provider slot. The host never reuses a
/// session after a close or a controller restart, even with an identical timer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewTimerSlot {
    pub session: u64,
    pub plugin_id: String,
    pub action_id: String,
    pub interval_ms: u32,
}

impl ViewTimerSlot {
    fn new(pid: &str, session: u64, timer: &iris_api::ViewTimer) -> Option<Self> {
        (!timer.action_id.is_empty()).then(|| Self {
            session,
            plugin_id: pid.to_owned(),
            action_id: timer.action_id.clone(),
            interval_ms: timer.interval_ms.clamp(250, 300_000),
        })
    }
}

pub(super) fn resolve_modal_timer(
    has_host_consent: bool,
    active_modal: Option<(&str, &PluginModal, u64)>,
) -> Option<ViewTimerSlot> {
    if has_host_consent {
        return None;
    }
    let (pid, modal, session) = active_modal?;
    ViewTimerSlot::new(pid, session, modal.timer.as_ref()?)
}

pub(super) fn resolve_sidebar_timers<'a>(
    has_host_consent: bool,
    active_modal: Option<(&str, &PluginModal)>,
    sidebar_panels: impl Iterator<Item = (&'a str, &'a SidebarPanel, u64)>,
) -> Vec<ViewTimerSlot> {
    if has_host_consent {
        return Vec::new();
    }
    let modal_action =
        active_modal.and_then(|(pid, modal)| Some((pid, modal.timer.as_ref()?.action_id.as_str())));
    sidebar_panels
        .filter_map(|(pid, panel, session)| {
            let timer = panel.timer.as_ref()?;
            if modal_action == Some((pid, timer.action_id.as_str())) {
                return None;
            }
            ViewTimerSlot::new(pid, session, timer)
        })
        .collect()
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
        let active = Some(1);
        state.on_presentation(active);
        assert!(state.status(&modal).is_some());
        state.on_edit();
        assert!(state.status(&modal).is_none());
        assert!(state.begin_submit(1, BTreeMap::new()).is_some());
        assert!(state.fail_submission_for(1, Some("invalid host")));
        assert_eq!(state.error(), Some("invalid host"));
        state.on_edit();
        assert_eq!(state.error(), None);
        assert!(state.status(&modal).is_none());
        assert!(state.begin_submit(1, BTreeMap::new()).is_some());
        assert!(state.status(&modal).is_none());
        state.on_edit();
        state.on_presentation(active);
        assert!(!state.is_submitting(1));
        assert!(state.status(&modal).is_none());
        assert!(state.begin_submit(1, BTreeMap::new()).is_some());
        state.on_presentation(active);
        assert!(state.status(&modal).is_some());
        state.on_edit();
        state.on_presentation(Some(2));
        assert!(state.status(&modal).is_some());
    }

    #[test]
    fn editing_preserves_in_flight_submitting_lock() {
        let mut state = PluginModalState::default();
        let values = BTreeMap::from([("host".into(), "https://example.com".into())]);
        assert_eq!(state.begin_submit(1, values.clone()), Some(values.clone()));
        assert!(state.is_submitting(1));
        // Duplicate submit while in flight is blocked.
        assert_eq!(state.begin_submit(1, values.clone()), None);

        // Editing invalidates feedback but keeps the single-flight lock intact.
        state.on_edit();
        assert_eq!(state.error(), None);
        assert!(state.is_submitting(1));
        assert_eq!(state.begin_submit(1, values), None);
        assert!(state.fail_submission_for(1, Some("outdated failure")));
        assert!(state.error().is_none());
        assert!(!state.is_submitting(1));

        // Full reset clears both error and submitting.
        let _ = state.begin_submit(1, BTreeMap::new());
        assert!(state.fail_submission_for(1, Some("failed")));
        state.on_cancel();
        assert_eq!(state.error(), None);
        assert!(!state.is_submitting(1));
    }
}
