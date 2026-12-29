//! Native entry points for an owner's inline actions and editor submissions.
use super::{OpenIn, WidgetRenderCtx, WidgetSurface, WindowShell, web_link};
use crate::ui::draft::Dialog;
use crate::ui::strings::feedback;
use gpui::{
    AnyElement, Context, IntoElement, ParentElement, PathPromptOptions, PromptButton, PromptLevel,
    Styled, Task, Window, div,
};
use iris_api::{
    content::{ContentInput, ContentOutcome, ContentTarget, TextAction},
    v2::{Id, WireU64},
};
use std::{collections::BTreeMap, rc::Rc, time::Duration};
use unicode_segmentation::UnicodeSegmentation;

use crate::ui::{
    kit::{
        Button, stable_element_id,
        text_buffer::{TextInputBuffers, text_area_key},
        tip,
    },
    views::model_listener,
};

struct Submission {
    owner: String,
    target: ContentTarget,
    action_id: String,
    _timeout: Task<()>,
}

#[derive(Default)]
pub(in crate::ui) struct State {
    pending: BTreeMap<Id, Submission>,
    results: Vec<iris_plugin_host::ContentReceipt>,
    files: Vec<iris_plugin_host::SelectedFile>,
}

impl State {
    fn remove_file(&mut self, owner: &str, target: &ContentTarget) {
        self.files.retain(|f| {
            if f.owner() == owner && f.target() == target {
                f.cancel();
                false
            } else {
                true
            }
        });
    }

    fn supersede(&mut self, owner: &str, target: &ContentTarget, action_id: &str) {
        self.results.retain(|r| {
            r.owner != owner
                || &r.target != target
                || (!matches!(target, ContentTarget::Editor { .. }) && r.action_id != action_id)
        });
    }

    fn has_attachment(&self, source: &Origin) -> bool {
        self.files
            .iter()
            .any(|file| file.owner() == source.owner && file.target() == &source.target)
    }

    fn unknown_invocation(&self, source: &Origin, action: &str) -> Option<Id> {
        self.results
            .iter()
            .find(|r| {
                r.plugin == source.pid
                    && r.owner == source.owner
                    && r.target == source.target
                    && r.action_id == action
                    && r.outcome == ContentOutcome::Unknown
            })
            .map(|r| r.invocation_id)
    }

    // Late confirmations only apply while their exact unknown operation is outstanding.
    // Keep rejection feedback bounded separately, so it cannot evict a retry warning.
    fn record(&mut self, receipt: &iris_plugin_host::ContentReceipt) -> bool {
        let first = self.pending.remove(&receipt.invocation_id).is_some();
        if first {
            self.remove_file(&receipt.owner, &receipt.target);
        } else if !self.results.iter().any(|r| {
            r.invocation_id == receipt.invocation_id && r.outcome == ContentOutcome::Unknown
        }) {
            return false;
        }
        self.supersede(&receipt.owner, &receipt.target, &receipt.action_id);
        if receipt.outcome != ContentOutcome::Confirmed {
            let same = |r: &&iris_plugin_host::ContentReceipt| r.outcome == receipt.outcome;
            if self.results.iter().filter(same).count() >= 64
                && let Some(index) = self.results.iter().position(|r| same(&r))
            {
                self.results.remove(index);
            }
            self.results.push(receipt.clone());
        }
        true
    }
}

#[derive(Clone)]
pub(super) struct Origin {
    pid: String,
    owner: String,
    target: ContentTarget,
    /// The dock panel showing a list row.
    panel: Option<Id>,
    /// Painted actions and native file pickers end with the form that opened
    /// them. Explicit editor receipts instead follow the draft revision.
    modal_session: Option<u64>,
    media: Id,
}

impl Origin {
    pub(super) fn capture(ctx: &WidgetRenderCtx<'_>, id: Option<String>) -> Self {
        let target = match ctx.surface {
            WidgetSurface::Row {
                mount_id,
                row_key,
                revision,
                ..
            } => ContentTarget::Row {
                mount_id: *mount_id,
                key: row_key.to_string(),
                revision: *revision,
                widget_id: id,
            },
            // Host validation keeps content widgets of a dock panel in list rows.
            WidgetSurface::Sidebar { .. } | WidgetSurface::Panel { .. } => ContentTarget::Sidebar {
                id: id.unwrap_or_default(),
            },
            WidgetSurface::Modal { modal_id, .. } => ContentTarget::Modal {
                modal_id: modal_id.to_string(),
                id: id.unwrap_or_default(),
            },
        };
        Self::binding(ctx, target)
    }

    fn binding(ctx: &WidgetRenderCtx<'_>, target: ContentTarget) -> Self {
        let shell = ctx.model.read(ctx.cx);
        Self {
            pid: ctx.pid.to_owned(),
            owner: shell
                .plugins()
                .window()
                .content_owner(ctx.pid)
                .unwrap_or_default(),
            target,
            panel: match ctx.surface {
                WidgetSurface::Row { panel, .. } => panel.map(|(id, _)| id),
                _ => None,
            },
            modal_session: ctx.surface.modal_session(),
            media: shell.plugins().generation().media,
        }
    }

    fn visible(&self, shell: &WindowShell) -> bool {
        if shell.prompt_covers_forms()
            || self
                .modal_session
                .is_some_and(|s| !shell.has_plugin_modal_session(s))
            || shell.plugins().window().content_owner(&self.pid).as_deref() != Some(&self.owner)
        {
            return false;
        }
        match &self.target {
            ContentTarget::Editor {
                modal_id: Some(id), ..
            }
            | ContentTarget::Modal { modal_id: id, .. } => shell
                .plugins()
                .window()
                .active_modal()
                .is_some_and(|(pid, modal)| pid == self.pid && modal.id == *id),
            _ => {
                !shell.has_floating_plugin_modal()
                    && match self.panel {
                        Some(id) => shell.plugins().window().has_panel(id),
                        None => {
                            shell.visible_plugin_panel().as_deref() == Some(self.pid.as_str())
                                || shell.workbench_content_visible(&self.pid)
                        }
                    }
            }
        }
    }

    pub(super) fn activate(
        &self,
        shell: &mut WindowShell,
        action: TextAction,
        _window: &mut Window,
        cx: &mut Context<WindowShell>,
    ) {
        if !self.visible(shell)
            || !shell.plugins().window().content_action_allowed(
                &self.pid,
                &self.owner,
                &self.target,
                &action,
            )
        {
            return;
        }
        match action {
            TextAction::Seek { seconds } if shell.plugins().generation().media == self.media => {
                let duration = shell.playback_view().state().duration;
                if shell.workbench_seekable() && (0.0..=duration).contains(&seconds) {
                    shell.commit_workbench_seek(seconds, cx);
                }
            }
            TextAction::Seek { .. } => (),
            TextAction::Link { url } => {
                let Some(target) = web_link(&url) else { return };
                let source = self.clone();
                let action = TextAction::Link { url };
                shell.confirm_plugin_link(
                    &self.pid,
                    target,
                    OpenIn::Browser,
                    move |s| {
                        source.visible(s)
                            && s.plugins().window().content_action_allowed(
                                &source.pid,
                                &source.owner,
                                &source.target,
                                &action,
                            )
                    },
                    cx,
                );
            }
            TextAction::Plugin { action_id } => self.send(shell, action_id, None, cx),
        }
    }

    pub(super) fn busy(&self, shell: &WindowShell, action_id: &str) -> bool {
        shell.plugin_ui.content.pending.values().any(|s| {
            s.owner == self.owner
                && s.target == self.target
                && (matches!(self.target, ContentTarget::Editor { .. }) || s.action_id == action_id)
        })
    }

    fn editor_revision(&self, shell: &WindowShell) -> Option<u64> {
        let ContentTarget::Editor {
            id,
            draft_key,
            modal_id,
        } = &self.target
        else {
            return None;
        };
        let key = text_area_key(&self.pid, modal_id.as_deref(), id, draft_key);
        shell
            .text_inputs
            .form_fields
            .get(&key)?
            .draft
            .as_ref()
            .map(|d| d.revision)
    }

    fn clear_editor(&self, fields: &mut TextInputBuffers, revision: u64) -> bool {
        let ContentTarget::Editor {
            id,
            draft_key,
            modal_id,
        } = &self.target
        else {
            return false;
        };
        fields.owns_text_area(&self.pid, &self.owner)
            && fields.confirm_text_area(&self.pid, id, draft_key, revision, modal_id.as_deref())
    }

    fn can_attach(
        &self,
        shell: &WindowShell,
        file: &iris_plugin_host::SelectedFile,
        revision: Option<u64>,
    ) -> bool {
        self.visible(shell)
            && !self.busy(shell, "")
            && self.editor_revision(shell) == revision
            && shell.plugins().window().selection_is_current(file)
    }

    fn send(
        &self,
        shell: &mut WindowShell,
        action_id: String,
        revision: Option<u64>,
        cx: &mut Context<WindowShell>,
    ) {
        if self.busy(shell, &action_id) || shell.prompt_covers_forms() {
            return;
        }
        let state = &shell.plugin_ui.content;
        if let Some(invocation) = state.unknown_invocation(self, &action_id) {
            let source = self.clone();
            let attached = state.has_attachment(self);
            let dialog = Dialog::repeat(shell.ui_locale(), move |s, _, cx| {
                // A late receipt may have arrived since the last UI poll.
                s.receive_content_results(cx);
                let state = &s.plugin_ui.content;
                if state.unknown_invocation(&source, &action_id) == Some(invocation)
                    && source.media == s.plugins().generation().media
                    && attached == state.has_attachment(&source)
                {
                    source.dispatch(s, action_id, revision, cx);
                }
            });
            shell.show_draft_dialog(dialog, cx);
            return;
        }
        self.dispatch(shell, action_id, revision, cx);
    }

    // Read the text only after consuming the decision. A recreated editor,
    // IME composition or even undo/redo invalidates the old authorization.
    fn draft_text<'a>(
        &self,
        fields: &'a TextInputBuffers,
        key: &str,
        revision: u64,
    ) -> Option<&'a str> {
        let field = fields.form_fields.get(key)?;
        let draft = field.draft.as_ref()?;
        (fields.owns_text_area(&self.pid, &self.owner)
            && draft.revision == revision
            && field.marked_range.is_none()
            && !field.is_secret())
        .then(|| field.text())
    }

    fn dispatch(
        &self,
        shell: &mut WindowShell,
        action_id: String,
        revision: Option<u64>,
        cx: &mut Context<WindowShell>,
    ) {
        if !self.visible(shell) || self.busy(shell, &action_id) {
            return;
        }
        let loc = shell.ui_locale();
        let input = if let ContentTarget::Editor {
            id,
            draft_key,
            modal_id,
        } = &self.target
        {
            let key = text_area_key(&self.pid, modal_id.as_deref(), id, draft_key);
            let Some(revision) = revision else { return };
            let Some(text) = self.draft_text(&shell.text_inputs, &key, revision) else {
                return;
            };
            if !shell.is_form_key_visible(&key) {
                return;
            }
            Some(ContentInput {
                text: text.to_owned(),
                revision: WireU64(revision),
                attachments: Vec::new(),
            })
        } else {
            None
        };
        let file = shell
            .plugin_ui
            .content
            .files
            .iter()
            .find(|f| f.owner() == self.owner && f.target() == &self.target);
        let result = shell.plugins().window().send_content_action(
            &self.pid,
            &self.owner,
            self.target.clone(),
            action_id.clone(),
            input,
            file,
        );
        let id = match result {
            Ok(id) => id,
            Err(iris_api::v2::ErrorCode::QuotaExceeded) => {
                shell.show_toast(feedback::message_too_large(loc), cx);
                return;
            }
            Err(_) => {
                shell.show_toast(feedback::submission_unavailable(loc), cx);
                return;
            }
        };
        let timer = cx.background_executor().timer(Duration::from_secs(60));
        let timeout = cx.spawn(async move |weak, cx| {
            timer.await;
            let _ = weak.update(cx, |shell, cx| {
                shell.plugins().window().expire_content_action(id);
                shell.receive_content_results(cx);
            });
        });
        shell
            .plugin_ui
            .content
            .supersede(&self.owner, &self.target, &action_id);
        shell.plugin_ui.content.pending.insert(
            id,
            Submission {
                owner: self.owner.clone(),
                target: self.target.clone(),
                action_id,
                _timeout: timeout,
            },
        );
        shell.notify_ui(cx);
    }
}

fn target(id: String, draft_key: String, modal_id: Option<&str>) -> ContentTarget {
    ContentTarget::Editor {
        id,
        draft_key,
        modal_id: modal_id.map(str::to_owned),
    }
}

/// One immutable editor binding shared by keyboard, buttons and the file picker.
/// Draft text and its revision always come from the live field at dispatch time.
pub(super) struct Editor {
    source: Origin,
    pub(super) field: String,
    action: String,
}

impl Editor {
    pub(super) fn new(
        ctx: &WidgetRenderCtx<'_>,
        id: String,
        draft_key: String,
        action: String,
    ) -> Self {
        let modal_id = ctx.surface.modal_id();
        Self {
            field: text_area_key(ctx.pid, modal_id, &id, &draft_key),
            source: Origin::binding(ctx, target(id, draft_key, modal_id)),
            action,
        }
    }

    pub(super) fn owner(&self) -> &str {
        &self.source.owner
    }

    pub(super) fn busy(&self, shell: &WindowShell) -> bool {
        self.source.busy(shell, &self.action)
    }

    pub(super) fn revision_matches(&self, shell: &WindowShell, painted: Option<u64>) -> bool {
        self.source.editor_revision(shell) == painted
    }

    pub(super) fn owns_visible_field(&self, shell: &WindowShell) -> bool {
        self.source.visible(shell)
            && shell.is_form_key_visible(&self.field)
            && shell
                .text_inputs
                .owns_text_area(&self.source.pid, self.owner())
    }

    pub(super) fn submit(
        &self,
        shell: &mut WindowShell,
        initial: &str,
        limit: usize,
        cx: &mut Context<WindowShell>,
    ) {
        if self.owner().is_empty()
            || !self.source.visible(shell)
            || !shell.is_form_key_visible(&self.field)
            || self.busy(shell)
        {
            return;
        }
        shell
            .text_inputs
            .bind_text_area_owner(&self.source.pid, self.owner());
        if !shell.text_inputs.ensure_text_area(&self.field, initial) {
            shell.show_toast(feedback::resolve_draft(shell.ui_locale()), cx);
            return;
        }
        let Some(current) = shell.text_inputs.form_fields.get(&self.field) else {
            return;
        };
        let Some(draft) = &current.draft else { return };
        if current.marked_range.is_some()
            || draft.oversized
            || current.text().graphemes(true).count() > limit
        {
            return;
        }
        let revision = draft.revision;
        self.source
            .send(shell, self.action.clone(), Some(revision), cx);
    }

    pub(super) fn copy_draft(
        &self,
        shell: &WindowShell,
        revision: u64,
        cx: &mut Context<WindowShell>,
    ) -> bool {
        if !self.owns_visible_field(shell) {
            return false;
        }
        let Some(text) = self
            .source
            .draft_text(&shell.text_inputs, &self.field, revision)
        else {
            return false;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()));
        true
    }

    // Clearing is a normal undoable edit. Confirmed delivery alone may
    // reset the undo stack. Attachment removal is a separate explicit action.
    fn clear_text(&self, fields: &mut TextInputBuffers, revision: u64) -> bool {
        if !fields.owns_text_area(&self.source.pid, self.owner()) {
            return false;
        }
        let Some(current) = fields.form_fields.get_mut(&self.field) else {
            return false;
        };
        if current.marked_range.is_some()
            || current.is_empty()
            || current
                .draft
                .as_ref()
                .is_none_or(|d| d.revision != revision)
        {
            return false;
        }
        current.clear();
        true
    }

    pub(super) fn clear(
        &self,
        shell: &mut WindowShell,
        revision: u64,
        window: &mut Window,
        cx: &mut Context<WindowShell>,
    ) {
        if self.owns_visible_field(shell)
            && !self.busy(shell)
            && self.clear_text(&mut shell.text_inputs, revision)
        {
            shell.text_inputs.focus_form(self.field.clone(), window, cx);
            window.notify_text_input_changed(&shell.text_inputs.form_focus);
            shell.notify_ui(cx);
        }
    }
    pub(super) fn result<'a>(
        &self,
        shell: &'a WindowShell,
        revision: Option<u64>,
    ) -> Option<&'a iris_plugin_host::ContentReceipt> {
        shell.plugin_ui.content.results.iter().rev().find(|r| {
            r.owner == self.source.owner
                && r.target == self.source.target
                && r.action_id == self.action
                && r.revision == revision
        })
    }

    pub(super) fn attachment_button(
        self: Rc<Self>,
        ctx: &WidgetRenderCtx<'_>,
        attachments: bool,
        busy: bool,
    ) -> Option<AnyElement> {
        let model = ctx.model;
        let shell = model.read(ctx.cx);
        let t = ctx.t;
        let source = &self.source;
        let file = shell
            .plugin_ui
            .content
            .files
            .iter()
            .find(|f| f.owner() == source.owner && f.target() == &source.target);
        let loc = shell.ui_locale();
        let button_id = stable_element_id("area-file", (&self.field, self.owner(), file.is_some()));
        if let Some(file) = file {
            let label = format!(
                "{} · {} B · {} → {}",
                file.name(),
                file.bytes(),
                shell.app.plugins().display_name(&source.pid),
                file.destination()
            );
            let remove = Button::compact_icon(button_id, crate::assets::Icon::Close, t)
                .tooltip(tip(loc.pick("移除文件", "Remove file"), None))
                .disabled(busy)
                .on_click(model_listener(model, move |shell, _, _, cx| {
                    if !self.source.visible(shell) || self.busy(shell) {
                        return;
                    }
                    shell
                        .plugin_ui
                        .content
                        .remove_file(self.owner(), &self.source.target);
                    shell.notify_ui(cx);
                }));
            return Some(
                super::hstack(4.)
                    .max_w_full()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .text_size(t.text_xs)
                            .text_color(t.text_muted)
                            .child(label),
                    )
                    .child(remove)
                    .into_any_element(),
            );
        }
        if !attachments {
            return None;
        }
        let add = Button::compact_icon(button_id, crate::assets::Icon::Plus, t)
            .tooltip(tip(loc.pick("选择文件", "Select file"), None))
            .disabled(busy)
            .on_click(model_listener(model, move |shell, _, window, cx| {
                if !self.source.visible(shell) || self.busy(shell) {
                    return;
                }
                let source = self.source.clone();
                let revision = source.editor_revision(shell);
                let Ok(picker) = shell.plugins().window().selection_picker(
                    &source.pid,
                    &source.owner,
                    &source.target,
                ) else {
                    return;
                };
                let request = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some(loc.pick("选择文件", "Select file").into()),
                });
                cx.spawn_in(window, async move |weak, cx| {
                    let Ok(Ok(Some(paths))) = request.await else {
                        return;
                    };
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    let snapshot = cx
                        .background_executor()
                        .spawn(async move { picker.snapshot(&path) })
                        .await;
                    let Ok(file) = snapshot else {
                        let _ = weak.update(cx, |shell, cx| {
                            shell.show_toast(feedback::attachment_size(loc), cx)
                        });
                        return;
                    };
                    let Ok(Some(prompt)) = weak.update_in(cx, |shell, window, cx| {
                        if !source.can_attach(shell, &file, revision) {
                            return None;
                        }
                        let plugin = shell.app.plugins().display_name(&source.pid);
                        let name = file.name();
                        let destination = file.destination();
                        let bytes = file.bytes();
                        let (question, detail) = if loc.is_zh() {
                            (
                                format!("将 {name} 发送到 {destination}？"),
                                format!("「{plugin}」会在你提交时上传它，{bytes} B。"),
                            )
                        } else {
                            (
                                format!("Send {name} to {destination}?"),
                                format!(
                                    "{plugin} will upload this file ({bytes} B) when you submit."
                                ),
                            )
                        };
                        Some(window.prompt(
                            PromptLevel::Warning,
                            &question,
                            Some(&detail),
                            &[
                                PromptButton::cancel(loc.pick("取消", "Cancel")),
                                PromptButton::new(loc.pick("允许上传", "Allow upload")),
                            ],
                            cx,
                        ))
                    }) else {
                        return;
                    };
                    if prompt.await.ok() != Some(1) {
                        return;
                    }
                    let _ = weak.update(cx, |shell, cx| {
                        if !source.can_attach(shell, &file, revision) {
                            return;
                        }
                        let files = &mut shell.plugin_ui.content.files;
                        if files.len() >= 4
                            || files
                                .iter()
                                .any(|f| f.owner() == file.owner() && f.target() == file.target())
                        {
                            shell.show_toast(feedback::remove_attachment_first(loc), cx);
                            return;
                        }
                        files.push(file);
                        shell.notify_ui(cx);
                    });
                })
                .detach();
            }));
        Some(add)
    }
}

impl WindowShell {
    pub(in crate::ui) fn receive_content_results(&mut self, cx: &mut Context<Self>) {
        let host = self.app.plugins().window();
        self.plugin_ui.content.files.retain(|file| {
            let keep = host.selection_is_current(file);
            if !keep {
                file.cancel();
            }
            keep
        });
        for receipt in self.plugins().window().take_content_results() {
            if self
                .plugins()
                .window()
                .content_owner(&receipt.plugin)
                .as_deref()
                != Some(&receipt.owner)
            {
                // Detaching an owner ends its timer, but cannot replace a live
                // plugin's retry warning in the bounded result history.
                self.plugin_ui
                    .content
                    .pending
                    .remove(&receipt.invocation_id);
                continue;
            }
            if !self.plugin_ui.content.record(&receipt) {
                continue;
            }
            self.notify_ui(cx);
            let visible = Origin {
                pid: receipt.plugin.clone(),
                owner: receipt.owner.clone(),
                target: receipt.target.clone(),
                panel: None,
                modal_session: None,
                media: self.plugins().generation().media,
            };
            if receipt.revision != visible.editor_revision(self) {
                continue;
            }
            if receipt.outcome == ContentOutcome::Confirmed
                && let Some(revision) = receipt.revision
            {
                visible.clear_editor(&mut self.text_inputs, revision);
            }
            if visible.visible(self)
                && self.plugins().window().content_action_allowed(
                    &receipt.plugin,
                    &receipt.owner,
                    &receipt.target,
                    &TextAction::Plugin {
                        action_id: receipt.action_id.clone(),
                    },
                )
            {
                let loc = self.ui_locale();
                let fallback = match receipt.outcome {
                    ContentOutcome::Confirmed => loc.pick("已提交", "Submitted"),
                    ContentOutcome::Rejected => loc.pick("对方没有接受", "Rejected"),
                    ContentOutcome::Unknown => loc.pick(
                        "结果未知，请核对后再试",
                        "Unknown result. Check before retrying.",
                    ),
                };
                let name = self.app.plugins().display_name(&receipt.plugin);
                let message = receipt.message.as_deref().unwrap_or(fallback);
                let label = if loc.is_zh() {
                    format!("{name}：{message}")
                } else {
                    format!("{name} · {message}")
                };
                if receipt.outcome == ContentOutcome::Confirmed {
                    self.show_toast(label, cx);
                } else {
                    self.show_error_toast(label, cx);
                }
            }
        }
    }
}

/// Disposable devtools profiles can observe control geometry and counts only.
#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Default)]
pub(in crate::ui) struct Probes {
    pub(in crate::ui) provider: Option<String>,
    pub(in crate::ui) change_provider: Option<gpui::Bounds<gpui::Pixels>>,
    pub(in crate::ui) choices: BTreeMap<String, gpui::Bounds<gpui::Pixels>>,
    pub(in crate::ui) buttons: BTreeMap<String, gpui::Bounds<gpui::Pixels>>,
    pub(in crate::ui) list: Option<gpui::Bounds<gpui::Pixels>>,
    pub(in crate::ui) rows: usize,
    pub(in crate::ui) first_index: usize,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(in crate::ui) fn probe(
    shell: &WindowShell,
    record: impl FnOnce(&mut Probes, gpui::Bounds<gpui::Pixels>) + 'static,
) -> AnyElement {
    let state = shell.workbench_ui.probes.content.clone();
    gpui::canvas(
        move |rect, window, _| {
            let visible = rect.intersect(&window.content_mask().bounds);
            if visible.size.width > gpui::px(0.) && visible.size.height > gpui::px(0.) {
                record(&mut state.borrow_mut(), visible);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_host::ContentReceipt;

    fn unknown(id: u64) -> ContentReceipt {
        ContentReceipt {
            invocation_id: Id(id),
            plugin: "test".to_owned(),
            owner: "1".to_owned(),
            target: target("body".into(), "first".into(), None),
            action_id: "send".to_owned(),
            revision: Some(3),
            outcome: ContentOutcome::Unknown,
            message: None,
        }
    }

    #[test]
    fn clearing_one_revision_is_undoable_and_invalidates_its_receipt() {
        let mut fields = TextInputBuffers::default();
        let key = text_area_key("test", None, "body", "first");
        let editor = Editor {
            field: key.clone(),
            action: "submit".into(),
            source: Origin {
                pid: "test".into(),
                owner: "live".into(),
                target: unknown(1).target,
                panel: None,
                modal_session: None,
                media: Id(0),
            },
        };
        fields.bind_text_area_owner("test", "live");
        assert!(fields.ensure_text_area(&key, "草稿"));
        let revision = fields.form_fields[&key].draft.as_ref().unwrap().revision;
        assert_eq!(
            editor.source.draft_text(&fields, &key, revision),
            Some("草稿")
        );
        assert!(editor.clear_text(&mut fields, revision));
        assert!(fields.form_fields[&key].text().is_empty());
        assert!(fields.form_fields.get_mut(&key).unwrap().undo());
        assert_eq!(fields.form_fields[&key].text(), "草稿");
        assert_eq!(editor.source.draft_text(&fields, &key, revision), None);
        assert!(!editor.source.clear_editor(&mut fields, revision));
        assert!(!editor.clear_text(&mut fields, revision));
        let current = fields.form_fields.get_mut(&key).unwrap();
        let revision = current.draft.as_ref().unwrap().revision;
        current.marked_range = Some(0..3);
        assert!(!editor.clear_text(&mut fields, revision));
    }

    #[test]
    fn receipt_only_clears_the_exact_idle_draft() {
        let mut fields = TextInputBuffers::default();
        let mut origin = Origin {
            pid: "test".into(),
            owner: "first".into(),
            target: unknown(1).target,
            panel: None,
            modal_session: None,
            media: Id(0),
        };
        let key = text_area_key("test", None, "body", "first");
        fields.bind_text_area_owner("test", "live");
        assert!(fields.ensure_text_area(&key, "draft"));
        let revision = fields.form_fields[&key].draft.as_ref().unwrap().revision;
        assert!(!origin.clear_editor(&mut fields, revision));
        origin.owner = "live".into();
        fields.form_fields.get_mut(&key).unwrap().marked_range = Some(0..1);
        assert!(!origin.clear_editor(&mut fields, revision));
        fields.form_fields.get_mut(&key).unwrap().marked_range = None;
        fields.form_fields.get_mut(&key).unwrap().insert_paste("!");
        assert!(!origin.clear_editor(&mut fields, revision));
        let latest = fields.form_fields[&key].draft.as_ref().unwrap().revision;
        assert!(origin.clear_editor(&mut fields, latest));
        assert!(fields.form_fields[&key].text().is_empty());
    }

    #[test]
    fn retry_is_bound_to_the_same_action_owner_target_and_outstanding_invocation() {
        let mut state = State::default();
        let mut receipt = unknown(42);
        let mut source = Origin {
            pid: receipt.plugin.clone(),
            owner: receipt.owner.clone(),
            target: receipt.target.clone(),
            panel: None,
            modal_session: None,
            media: Id(7),
        };
        state.results.push(receipt.clone());
        assert_eq!(state.unknown_invocation(&source, "send"), Some(Id(42)));
        assert_eq!(state.unknown_invocation(&source, "other"), None);
        source.owner = "replacement".into();
        assert_eq!(state.unknown_invocation(&source, "send"), None);
        source.owner.clone_from(&receipt.owner);
        source.target = target("body".into(), "second".into(), None);
        assert_eq!(state.unknown_invocation(&source, "send"), None);
        source.target = receipt.target.clone();
        receipt.outcome = ContentOutcome::Confirmed;
        assert!(state.record(&receipt));
        assert_eq!(state.unknown_invocation(&source, "send"), None);
        state.results.push(unknown(43));
        assert_ne!(state.unknown_invocation(&source, "send"), Some(Id(42)));
    }

    #[test]
    fn resubmission_supersedes_the_previous_unknown_even_if_text_did_not_change() {
        let mut state = State::default();
        let mut first = unknown(1);
        state.results.push(first.clone());
        state.supersede("1", &first.target, "send");
        first.outcome = ContentOutcome::Confirmed;
        assert!(!state.record(&first));
        state.results.push(unknown(2));
        assert!(!state.record(&first));
        assert_eq!(state.results[0].invocation_id, Id(2));
    }

    #[test]
    fn other_rejections_cannot_displace_an_unknown_operation() {
        let mut state = State::default();
        state.results.push(unknown(1));
        for id in 2..70 {
            let mut receipt = unknown(id);
            receipt.target = target("body".into(), format!("other-{id}"), None);
            state.results.push(receipt.clone());
            receipt.outcome = ContentOutcome::Rejected;
            assert!(state.record(&receipt));
        }
        assert_eq!(state.results.len(), 65);
        let mut first = unknown(1);
        first.outcome = ContentOutcome::Confirmed;
        assert!(state.record(&first));
        assert!(!state.record(&first));
    }
}
