//! Only host-rendered controls can originate an action. A rendered row is
//! identified by its mount, key and revision, never by a recycled row index.
use super::{Binding, WindowSession};
use crate::{
    hub::EventOrigin,
    instance::next_id,
    selection::{SelectedFile, SelectionPicker, Snapshot},
    url_resolver::{TransportKind, normalize_url},
};
use iris_api::{
    Widget,
    content::{ContentAction, ContentInput, ContentOutcome, ContentTarget, TextAction},
    v2::{Capability, ErrorCode, HostCommand, HostEvent, Id},
};
use iris_base::net::http_client::HttpCancel;
use std::{cell::RefCell, collections::BTreeMap, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug)]
pub struct ContentReceipt {
    pub invocation_id: Id,
    pub plugin: String,
    pub owner: String,
    pub action_id: String,
    pub target: ContentTarget,
    pub revision: Option<u64>,
    pub outcome: ContentOutcome,
    pub message: Option<String>,
}

struct Pending {
    binding: Arc<Binding>,
    receipt: ContentReceipt,
    cancel: HttpCancel,
    selection: Option<(Id, Arc<Snapshot>)>,
}

impl Pending {
    fn revoke(&mut self) {
        if let Some((id, data)) = self.selection.take() {
            self.binding.uploads.revoke(id);
            data.cancel.cancel();
        }
    }
}

#[derive(Default)]
pub(super) struct Content {
    pending: RefCell<BTreeMap<Id, Pending>>,
    receipts: RefCell<Vec<ContentReceipt>>,
    unknown: RefCell<BTreeMap<Id, (std::sync::Weak<Binding>, ContentReceipt)>>,
}

impl Content {
    // Stop file transfers at the media boundary, even before the next UI poll.
    // The original invocation can still report the outcome of a remote write.
    pub(super) fn revoke_selections(&mut self) {
        for entry in self.pending.get_mut().values_mut() {
            entry.revoke();
        }
    }

    pub(super) fn detach(&mut self, plugin: &str) {
        self.unknown
            .get_mut()
            .retain(|_, (_, r)| r.plugin != plugin);
        for (_, mut entry) in self
            .pending
            .get_mut()
            .extract_if(.., |_, entry| entry.receipt.plugin == plugin)
        {
            entry.cancel.cancel();
            entry.revoke();
            self.receipts.get_mut().push(entry.receipt);
        }
    }

    fn finish(&self, mut entry: Pending) {
        entry.revoke();
        if entry.receipt.outcome == ContentOutcome::Unknown {
            let mut unknown = self.unknown.borrow_mut();
            if unknown.len() >= 64 {
                unknown.pop_first();
            }
            unknown.insert(
                entry.receipt.invocation_id,
                (Arc::downgrade(&entry.binding), entry.receipt.clone()),
            );
        }
        self.receipts.borrow_mut().push(entry.receipt);
    }

    pub(super) fn receive(&self, binding: &Arc<Binding>, command: &HostCommand) -> bool {
        let HostCommand::ContentResult {
            invocation_id,
            outcome,
            message,
        } = command
        else {
            return false;
        };
        let mut pending = self.pending.borrow_mut();
        if pending
            .get(invocation_id)
            .is_some_and(|entry| Arc::ptr_eq(binding, &entry.binding))
            && let Some(mut entry) = pending.remove(invocation_id)
        {
            entry.receipt.outcome = *outcome;
            entry.receipt.message.clone_from(message);
            self.finish(entry);
        } else if *outcome != ContentOutcome::Unknown {
            let mut unknown = self.unknown.borrow_mut();
            if unknown
                .get(invocation_id)
                .and_then(|(b, _)| b.upgrade())
                .is_some_and(|b| Arc::ptr_eq(binding, &b))
                && let Some((_, mut receipt)) = unknown.remove(invocation_id)
            {
                receipt.outcome = *outcome;
                receipt.message.clone_from(message);
                self.receipts.borrow_mut().push(receipt);
            }
        }
        true
    }
}

impl Drop for Content {
    fn drop(&mut self) {
        for action in self.pending.get_mut().values_mut() {
            action.revoke();
            action.cancel.cancel();
        }
    }
}

fn find_editor<'a>(widgets: &'a [Widget], id: &str, draft: &str) -> Option<&'a Widget> {
    widgets.iter().find_map(|widget| match widget {
        Widget::TextArea {
            id: key, draft_key, ..
        } if key == id && draft_key == draft => Some(widget),
        Widget::Row { children, .. }
        | Widget::Column { children, .. }
        | Widget::Card { children, .. } => find_editor(children, id, draft),
        _ => None,
    })
}

fn contains(widgets: &[Widget], target: &ContentTarget, action: &TextAction) -> bool {
    widgets.iter().any(|widget| match widget {
        Widget::Card { children, .. }
        | Widget::Column { children, .. }
        | Widget::Row { children, .. } => contains(children, target, action),
        Widget::RichText { id, content, .. } => {
            let key = match target {
                ContentTarget::Sidebar { id }
                | ContentTarget::Modal { id, .. }
                | ContentTarget::Row {
                    widget_id: Some(id),
                    ..
                } => id,
                _ => return false,
            };
            id == key && content.spans().any(|s| s.action.as_ref() == Some(action))
        }
        Widget::Button {
            action_id,
            disabled: false,
            ..
        } => {
            matches!(
                target,
                ContentTarget::Row {
                    widget_id: None,
                    ..
                }
            ) && matches!(action, TextAction::Plugin { action_id: id } if id == action_id)
        }
        _ => false,
    })
}

impl WindowSession {
    /// Window-local identity. Invalidated with the installation's live binding.
    pub fn content_owner(&self, pid: &str) -> Option<String> {
        let slot = self.slots.get(pid)?;
        let binding = self.binding(pid)?;
        if !Arc::ptr_eq(&slot.binding, binding) || !binding.manifest.supports_content() {
            return None;
        }
        slot.content_owner.map(|id| id.to_string())
    }

    pub fn content_action_allowed(
        &self,
        pid: &str,
        owner: &str,
        target: &ContentTarget,
        action: &TextAction,
    ) -> bool {
        if self.content_owner(pid).as_deref() != Some(owner) {
            return false;
        }
        let slot = &self.slots[pid];
        let grants = &slot.binding.installed.grants;
        if matches!(action, TextAction::Seek { .. })
            && !grants.contains(&Capability::ControlPlayback)
        {
            return false;
        }
        match target {
            ContentTarget::Row {
                mount_id,
                key,
                revision,
                ..
            } => {
                grants.contains(&self.collection_capability(pid, *mount_id))
                    && self
                        .collection_row(pid, *mount_id, key, *revision)
                        .is_some_and(|row| contains(&row.widgets, target, action))
            }
            ContentTarget::Editor { .. } => {
                matches!((self.active_editor(pid, target), action),
                    (Some(Widget::TextArea { submit_action, .. }), TextAction::Plugin { action_id })
                        if submit_action == action_id)
            }
            ContentTarget::Modal { modal_id, .. } => {
                grants.contains(&Capability::UiModal)
                    && self.active_modal().is_some_and(|(active, modal)| {
                        active == pid
                            && modal.id == *modal_id
                            && contains(&modal.widgets, target, action)
                    })
            }
            _ => {
                grants.contains(&Capability::UiSidebar)
                    && slot.sidebar().is_some_and(|panel| {
                        panel
                            .sections
                            .iter()
                            .any(|s| contains(&s.widgets, target, action))
                    })
            }
        }
    }

    fn active_editor(&self, pid: &str, target: &ContentTarget) -> Option<&Widget> {
        let ContentTarget::Editor {
            id,
            draft_key,
            modal_id,
        } = target
        else {
            return None;
        };
        let slot = self.slots.get(pid)?;
        let grants = &slot.binding.installed.grants;
        if let Some(modal_id) = modal_id {
            self.active_modal()
                .filter(|(active, modal)| {
                    grants.contains(&Capability::UiModal) && *active == pid && modal.id == *modal_id
                })
                .and_then(|(_, modal)| find_editor(&modal.widgets, id, draft_key))
        } else {
            slot.sidebar()
                .filter(|_| grants.contains(&Capability::UiSidebar))?
                .sections
                .iter()
                .find_map(|s| find_editor(&s.widgets, id, draft_key))
        }
    }

    pub fn selection_picker(
        &self,
        pid: &str,
        owner: &str,
        target: &ContentTarget,
    ) -> Result<SelectionPicker, ErrorCode> {
        let binding = self.binding(pid).ok_or(ErrorCode::StaleHandle)?;
        let grants = &binding.installed.grants;
        if self.content_owner(pid).as_deref() != Some(owner)
            || !grants.contains(&Capability::UploadSelection)
            || !grants.contains(&Capability::NetHttp)
        {
            return Err(ErrorCode::Denied);
        }
        let Some(Widget::TextArea {
            attachments: Some(destination),
            ..
        }) = self.active_editor(pid, target)
        else {
            return Err(ErrorCode::StaleHandle);
        };
        let url = normalize_url(destination, TransportKind::Http)?;
        if url.scheme() != "https" {
            return Err(ErrorCode::Denied);
        }
        Ok(SelectionPicker {
            plugin: pid.to_owned(),
            media: self.generation().media,
            ledger: self.client.ledger().ok_or(ErrorCode::Cancelled)?,
            installation: binding.installed.installation_id.clone(),
            owner: owner.to_owned(),
            target: target.clone(),
            url,
        })
    }

    pub fn selection_is_current(&self, file: &SelectedFile) -> bool {
        file.picker.media == self.generation().media
            && !file.data.cancel.is_cancelled()
            && self
                .selection_picker(file.plugin(), file.owner(), file.target())
                .is_ok_and(|picker| picker.url == file.data.url)
    }

    pub fn send_content_action(
        &self,
        pid: &str,
        owner: &str,
        target: ContentTarget,
        action_id: String,
        mut input: Option<ContentInput>,
        file: Option<&SelectedFile>,
    ) -> Result<Id, ErrorCode> {
        if !self.content_action_allowed(
            pid,
            owner,
            &target,
            &TextAction::Plugin {
                action_id: action_id.clone(),
            },
        ) || matches!(target, ContentTarget::Editor { .. }) != input.is_some()
        {
            return Err(ErrorCode::StaleHandle);
        }
        let binding = self.binding(pid).ok_or(ErrorCode::StaleHandle)?;
        if let Some(input) = &input {
            let Some(Widget::TextArea { max_chars, .. }) = self.active_editor(pid, &target) else {
                return Err(ErrorCode::StaleHandle);
            };
            if input.text.len() > iris_api::v2::MESSAGE_LIMIT
                || input
                    .text
                    .graphemes(true)
                    .nth(*max_chars as usize)
                    .is_some()
            {
                return Err(ErrorCode::QuotaExceeded);
            }
        }
        let mut pending = self.content.pending.borrow_mut();
        if pending.len() + self.content.receipts.borrow().len() >= 64
            || pending.values().any(|p| {
                let r = &p.receipt;
                r.owner == owner
                    && r.target == target
                    && (input.is_some() || r.action_id == action_id)
            })
        {
            return Err(ErrorCode::Backpressure);
        }
        let invocation_id = Id(next_id()?);
        let cancel = HttpCancel::default();
        binding.link_request(&cancel)?;
        if input.as_ref().is_some_and(|i| !i.attachments.is_empty()) {
            return Err(ErrorCode::Denied);
        }
        let selection = if let Some(file) = file {
            if file.plugin() != pid
                || file.owner() != owner
                || file.target() != &target
                || !self.selection_is_current(file)
            {
                return Err(ErrorCode::Denied);
            }
            // The network worker may already own the snapshot by the time
            // the UI next polls. Revoke its socket on binding loss as well.
            binding.link_request(&file.data.cancel)?;
            let id = Id(next_id()?);
            input.as_mut().ok_or(ErrorCode::Denied)?.attachments.push(
                iris_api::content::Selection {
                    id,
                    name: file.name.clone(),
                    bytes: iris_api::v2::WireU64(file.bytes() as u64),
                },
            );
            Some((id, file.data.clone()))
        } else {
            None
        };
        let receipt = ContentReceipt {
            invocation_id,
            owner: owner.to_owned(),
            plugin: pid.to_owned(),
            target: target.clone(),
            action_id: action_id.clone(),
            revision: input.as_ref().map(|i| i.revision.0),
            outcome: ContentOutcome::Unknown,
            message: None,
        };
        if let Some((id, data)) = &selection {
            binding
                .uploads
                .publish(*id, self.client.window_id(), invocation_id, data);
        }
        if let Err(error) = self.client.send_workbench(
            pid,
            HostEvent::ContentAction {
                action: ContentAction {
                    invocation_id,
                    action_id,
                    target,
                    input,
                },
            },
            EventOrigin::Bound {
                installation: binding.installed.installation_id.clone(),
                digest: binding.installed.digest,
                preset: None,
                request_scope: crate::scope::EventRequest::Work(cancel.clone()),
            },
        ) {
            if let Some((id, _)) = selection {
                binding.uploads.revoke(id);
            }
            return Err(error);
        }
        pending.insert(
            invocation_id,
            Pending {
                binding: binding.clone(),
                receipt,
                cancel,
                selection,
            },
        );
        Ok(invocation_id)
    }

    pub fn expire_content_action(&self, id: Id) {
        if let Some(entry) = self.content.pending.borrow_mut().remove(&id) {
            entry.cancel.cancel();
            self.content.finish(entry);
        }
    }

    pub fn take_content_results(&self) -> Vec<ContentReceipt> {
        std::mem::take(&mut *self.content.receipts.borrow_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::{
        TestDir, activate_ws, build_plugin_zip_with_events, single_reply_wat, wait,
    };
    use iris_api::{
        SidebarPanel, SidebarSection,
        v2::{Reply, WireU64},
    };
    const PID: &str = "test.content";

    fn panel(attachments: Option<String>) -> HostCommand {
        HostCommand::SetSidebar {
            panel: Some(Box::new(SidebarPanel {
                title: "Compose".into(),
                timer: None,
                sections: vec![SidebarSection {
                    heading: String::new(),
                    collapsed: false,
                    collapsible: false,
                    widgets: vec![Widget::TextArea {
                        id: "body".into(),
                        draft_key: "item-a".into(),
                        submit_action: "send".into(),
                        placeholder: String::new(),
                        initial: String::new(),
                        min_rows: 2,
                        max_rows: 4,
                        max_chars: 4000,
                        submit_keys: Default::default(),
                        attachments,
                    }],
                }],
            })),
        }
    }

    fn editor() -> ContentTarget {
        ContentTarget::Editor {
            id: "body".into(),
            draft_key: "item-a".into(),
            modal_id: None,
        }
    }

    #[test]
    fn editor_requires_subscription_and_separate_upload_permission() {
        let mut plain = panel(None);
        assert_eq!(
            crate::validation::prepare_content(std::slice::from_mut(&mut plain), false, false),
            Err(ErrorCode::Denied)
        );
        assert_eq!(
            crate::validation::prepare_content(std::slice::from_mut(&mut plain), true, false),
            Ok(None)
        );
        let mut upload = panel(Some("https://example.com/upload".into()));
        assert!(
            crate::validation::prepare_content(std::slice::from_mut(&mut upload), true, false)
                .is_err()
        );
        assert_eq!(
            crate::validation::prepare_content(std::slice::from_mut(&mut upload), true, true),
            Ok(None)
        );
        crate::validation::command(&upload).unwrap();
        assert!(crate::validation::command(&panel(Some("file:///private".into()))).is_err());
        assert!(crate::validation::command(&panel(Some("http://example.org".into()))).is_err());
    }

    #[test]
    fn editor_acknowledgements_require_the_original_window_and_invocation() {
        let dir = TestDir::new("content-receipts");
        let reply = serde_json::to_string(&Reply::Ok {
            ok: vec![panel(Some("https://example.org/upload".into()))],
        })
        .unwrap();
        let archive = build_plugin_zip_with_events(
            PID,
            &[
                Capability::UiSidebar,
                Capability::UploadSelection,
                Capability::NetHttp,
            ],
            &single_reply_wat(&reply),
            &["content"],
        );
        let host = crate::open_host_with_bundled_package(&dir.0, PID, &archive).unwrap();
        let (mut left, _left_wake) = host.open_window(&[], "");
        let (mut right, _right_wake) = host.open_window(&[], "");
        for window in [&mut left, &mut right] {
            activate_ws(window, PID);
            wait(|| {
                window.poll();
                !window.sidebar_panels().is_empty()
            });
        }
        let owner = left.content_owner(PID).unwrap();
        let input = || {
            Some(ContentInput {
                text: "draft\n🙂".into(),
                revision: WireU64(7),
                attachments: vec![],
            })
        };
        let send = |window: &WindowSession| {
            window.send_content_action(PID, &owner, editor(), "send".into(), input(), None)
        };
        assert_eq!(send(&right), Err(ErrorCode::StaleHandle));
        assert_eq!(
            left.send_content_action(
                PID,
                &owner,
                editor(),
                "unknown-action".into(),
                input(),
                None
            ),
            Err(ErrorCode::StaleHandle)
        );
        let mut too_big = input().unwrap();
        too_big.text = "\n".repeat(iris_api::v2::MESSAGE_LIMIT);
        assert_eq!(
            left.send_content_action(PID, &owner, editor(), "send".into(), Some(too_big), None),
            Err(ErrorCode::QuotaExceeded)
        );
        let mut over_limit = input().unwrap();
        over_limit.text = "a".repeat(4001);
        assert_eq!(
            left.send_content_action(PID, &owner, editor(), "send".into(), Some(over_limit), None),
            Err(ErrorCode::QuotaExceeded)
        );
        let mut at_limit = input().unwrap();
        at_limit.text = "a\u{0301}".repeat(4000);
        let first = left
            .send_content_action(PID, &owner, editor(), "send".into(), Some(at_limit), None)
            .unwrap();
        assert_eq!(send(&left), Err(ErrorCode::Backpressure));
        let binding = left.binding(PID).unwrap().clone();
        let ack = |invocation_id, outcome| HostCommand::ContentResult {
            invocation_id,
            outcome,
            message: None,
        };
        let success = ack(first, ContentOutcome::Confirmed);
        right.content.receive(&binding, &success);
        assert!(right.take_content_results().is_empty());
        left.content
            .receive(&binding, &ack(Id(first.0 + 100), ContentOutcome::Confirmed));
        left.poll();
        assert!(left.take_content_results().is_empty());
        left.expire_content_action(first);
        assert_eq!(
            left.take_content_results()[0].outcome,
            ContentOutcome::Unknown
        );
        left.content.receive(&binding, &success);
        left.content.receive(&binding, &success);
        let reconciled = left.take_content_results();
        assert_eq!(reconciled.len(), 1);
        assert_eq!(reconciled[0].revision, Some(7));
        assert_eq!(reconciled[0].outcome, ContentOutcome::Confirmed);
        let second = send(&left).unwrap();
        left.content
            .receive(&binding, &ack(second, ContentOutcome::Rejected));
        left.content
            .receive(&binding, &ack(second, ContentOutcome::Confirmed));
        assert_eq!(
            left.take_content_results()[0].outcome,
            ContentOutcome::Rejected
        );
        let path = dir.0.join("upload.bin");
        std::fs::write(&path, "selected").unwrap();
        let file = left
            .selection_picker(PID, &owner, &editor())
            .unwrap()
            .snapshot(&path)
            .unwrap();
        assert!(left.selection_is_current(&file));
        assert!(!right.selection_is_current(&file));
        let third = left
            .send_content_action(PID, &owner, editor(), "send".into(), input(), Some(&file))
            .unwrap();
        left.advance_seek().unwrap();
        assert!(left.selection_is_current(&file));
        left.advance_media().unwrap();
        assert!(file.data.cancel.is_cancelled());
        assert!(!left.selection_is_current(&file));
        left.content
            .receive(&binding, &ack(third, ContentOutcome::Confirmed));
        assert_eq!(
            left.take_content_results()[0].outcome,
            ContentOutcome::Confirmed
        );
        assert!(
            left.send_content_action(PID, &owner, editor(), "send".into(), input(), Some(&file))
                .is_err()
        );
        let selected = left
            .selection_picker(PID, &owner, &editor())
            .unwrap()
            .snapshot(&path)
            .unwrap();
        let last = left
            .send_content_action(
                PID,
                &owner,
                editor(),
                "send".into(),
                input(),
                Some(&selected),
            )
            .unwrap();
        left.client.set_enabled(PID, false).unwrap();
        wait(|| selected.data.cancel.is_cancelled());
        wait(|| {
            left.poll();
            !left.slots.contains_key(PID)
        });
        let receipts = left.take_content_results();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].invocation_id, last);
        assert_eq!(receipts[0].outcome, ContentOutcome::Unknown);
        left.content
            .receive(&binding, &ack(last, ContentOutcome::Confirmed));
        assert!(left.take_content_results().is_empty());
    }
}
