//! Native entry points for an owner's inline actions and editor submissions.
use super::{WidgetRenderCtx, WidgetSurface, WindowShell};
use crate::theme::ThemeTokens;
use gpui::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement, PathPromptOptions, PromptButton,
    PromptLevel, SharedString, Styled, Task, Window, div,
};
use iris_api::{
    Widget,
    content::{ContentInput, ContentOutcome, ContentTarget, TextAction},
    v2::{Id, WireU64},
};
use std::{collections::BTreeMap, time::Duration};

use crate::ui::{
    kit::{form::chip_button, text_buffer::text_area_key},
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
    pub(super) fn remove_file(&mut self, owner: &str, target: &ContentTarget) {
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
    media: Id,
}

impl Origin {
    pub(super) fn capture(ctx: &WidgetRenderCtx<'_>, id: Option<String>) -> Self {
        let shell = ctx.model.read(ctx.cx);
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
            media: shell.plugins().generation().media,
        }
    }

    fn visible(&self, shell: &WindowShell) -> bool {
        if shell.has_trusted_modal()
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
                let Ok(parsed) = url::Url::parse(&url) else {
                    return;
                };
                if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
                    return;
                }
                if shell.confirm_destructive(format!("external:{}:{url}", self.owner), cx) {
                    cx.open_url(parsed.as_str());
                } else {
                    let prompt = shell
                        .ui_locale()
                        .pick("再次点击以打开", "Click again to open");
                    shell.show_toast(
                        format!("{prompt} {}", parsed.origin().ascii_serialization()),
                        cx,
                    );
                }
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
        input: Option<ContentInput>,
        cx: &mut Context<WindowShell>,
    ) {
        let loc = shell.ui_locale();
        let state = &shell.plugin_ui.content;
        if self.busy(shell, &action_id) {
            return;
        }
        if let Some(receipt) = state.results.iter().find(|r| {
            r.owner == self.owner
                && r.target == self.target
                && r.action_id == action_id
                && r.outcome == ContentOutcome::Unknown
        }) && !shell
            .confirm_destructive(format!("content-repeat:{}", receipt.invocation_id.0), cx)
        {
            shell.show_toast(
                loc.pick(
                    "上次操作结果未知，再次点击可能重复提交",
                    "Unknown result. Click again only if safe to repeat.",
                ),
                cx,
            );
            return;
        }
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
                shell.show_toast(
                    loc.pick("内容超出消息限制，未发送", "Message too large. Not sent."),
                    cx,
                );
                return;
            }
            Err(_) => {
                shell.show_toast(
                    loc.pick(
                        "目标已变化或队列已满，未发送",
                        "Target changed or queue full. Not sent.",
                    ),
                    cx,
                );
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

pub(super) fn target(id: &str, draft_key: &str, modal_id: Option<&str>) -> ContentTarget {
    ContentTarget::Editor {
        id: id.to_owned(),
        draft_key: draft_key.to_owned(),
        modal_id: modal_id.map(str::to_owned),
    }
}

pub(super) fn submitting(
    shell: &WindowShell,
    pid: &str,
    id: &str,
    draft_key: &str,
    modal_id: Option<&str>,
) -> bool {
    let Some(owner) = shell.plugins().window().content_owner(pid) else {
        return false;
    };
    let key = target(id, draft_key, modal_id);
    shell
        .plugin_ui
        .content
        .pending
        .values()
        .any(|s| s.owner == owner && s.target == key)
}

pub(super) fn editor_footer(
    model: &Entity<WindowShell>,
    pid: &str,
    area: &Widget,
    cx: &App,
    modal_id: Option<&str>,
) -> AnyElement {
    let Widget::TextArea {
        id,
        draft_key,
        attachments,
        submit_action,
        ..
    } = area
    else {
        return div().into_any_element();
    };
    let shell = model.read(cx);
    let t = ThemeTokens::of(cx);
    let key = target(id, draft_key, modal_id);
    let owner = shell
        .plugins()
        .window()
        .content_owner(pid)
        .unwrap_or_default();
    let revision = shell
        .text_inputs
        .form_fields
        .get(&text_area_key(pid, modal_id, id, draft_key))
        .and_then(|s| s.draft.as_ref())
        .map(|d| d.revision);
    let message = shell
        .plugin_ui
        .content
        .results
        .iter()
        .rev()
        .find(|r| {
            r.owner == owner
                && r.target == key
                && r.action_id == *submit_action
                && r.revision == revision
        })
        .map(|r| {
            r.message.clone().unwrap_or_else(|| {
                let loc = shell.ui_locale();
                if r.outcome == ContentOutcome::Rejected {
                    loc.pick("提交被拒绝，草稿已保留", "Rejected. Draft retained.")
                } else {
                    loc.pick(
                        "结果未知，请先核对再提交",
                        "Unknown result. Check before resubmitting.",
                    )
                }
                .to_owned()
            })
        });
    let footer = div()
        .flex()
        .flex_col()
        .text_size(t.text_xs)
        .text_color(t.text_dim)
        .children(message);
    let file = shell
        .plugin_ui
        .content
        .files
        .iter()
        .find(|f| f.owner() == owner && f.target() == &key);
    let loc = shell.ui_locale();
    let pid = pid.to_owned();
    let button_id = SharedString::from(format!(
        "file-{owner}-{}-{id}-{draft_key}",
        modal_id.unwrap_or_default()
    ));
    if let Some(file) = file {
        let label = format!(
            "{} · {} B · {} → {}",
            file.name(),
            file.bytes(),
            pid,
            file.destination()
        );
        let remove = chip_button(button_id, loc.pick("移除文件", "Remove file"), false, t)
            .on_click(model_listener(model, move |shell, _, _, cx| {
                shell.plugin_ui.content.remove_file(&owner, &key);
                shell.notify_ui(cx);
            }));
        return footer.child(label).child(remove).into_any_element();
    }
    if attachments.is_none() {
        return footer.into_any_element();
    }
    let source = Origin {
        pid,
        owner,
        target: key,
        panel: None,
        media: shell.plugins().generation().media,
    };
    let add = chip_button(button_id, loc.pick("选择文件", "Select file"), false, t)
        .disabled(submitting(shell, &source.pid, id, draft_key, modal_id))
        .on_click(model_listener(model, move |shell, _, window, cx| {
            if !source.visible(shell) || source.busy(shell, "") {
                return;
            }
            let source = source.clone();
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
            let pid = source.pid.clone();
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
                        shell.show_toast(
                            loc.pick(
                                "请选择不超过 8 MiB 的非空普通文件",
                                "Choose a regular file up to 8 MiB, larger than zero bytes",
                            ),
                            cx,
                        )
                    });
                    return;
                };
                let Ok(Some(prompt)) = weak.update_in(cx, |shell, window, cx| {
                    if !source.can_attach(shell, &file, revision) {
                        return None;
                    }
                    let detail = format!(
                        "{} · {} B\n{} → {}",
                        file.name(),
                        file.bytes(),
                        pid,
                        file.destination()
                    );
                    Some(window.prompt(
                        PromptLevel::Warning,
                        loc.pick(
                            "允许提交时上传此文件？",
                            "Allow uploading this file when submitted?",
                        ),
                        Some(&detail),
                        &[
                            PromptButton::cancel(loc.pick("取消", "Cancel")),
                            PromptButton::new(loc.pick("允许", "Allow")),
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
                        shell.show_toast(
                            loc.pick("请先移除已选文件", "Remove a selected file first"),
                            cx,
                        );
                        return;
                    }
                    files.push(file);
                    shell.notify_ui(cx);
                });
            })
            .detach();
        }));
    footer.child(add).into_any_element()
}

impl WindowShell {
    pub(in crate::ui) fn submit_text_area(
        &mut self,
        pid: &str,
        area: &Widget,
        text: String,
        revision: u64,
        (owner, modal): (&str, Option<&str>),
        cx: &mut Context<Self>,
    ) {
        let Widget::TextArea {
            id,
            draft_key,
            submit_action,
            ..
        } = area
        else {
            return;
        };
        let source = Origin {
            pid: pid.to_owned(),
            owner: owner.to_owned(),
            target: target(id, draft_key, modal),
            panel: None,
            media: self.plugins().generation().media,
        };
        if source.visible(self) {
            source.send(
                self,
                submit_action.clone(),
                Some(ContentInput {
                    text,
                    revision: WireU64(revision),
                    attachments: Vec::new(),
                }),
                cx,
            );
        }
    }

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
                media: self.plugins().generation().media,
            };
            if receipt.revision != visible.editor_revision(self) {
                continue;
            }
            if receipt.outcome == ContentOutcome::Confirmed
                && let ContentTarget::Editor {
                    id,
                    draft_key,
                    modal_id,
                } = &receipt.target
                && let Some(revision) = receipt.revision
            {
                self.text_inputs.confirm_text_area(
                    &receipt.plugin,
                    id,
                    draft_key,
                    revision,
                    modal_id.as_deref(),
                );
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
                    ContentOutcome::Confirmed => loc.pick("已确认", "Confirmed"),
                    ContentOutcome::Rejected => loc.pick("操作被拒绝", "Rejected"),
                    ContentOutcome::Unknown => loc.pick(
                        "结果未知，请核对后再试",
                        "Unknown result. Check before retrying.",
                    ),
                };
                self.show_toast(
                    format!(
                        "{} · {}",
                        receipt.plugin,
                        receipt.message.as_deref().unwrap_or(fallback)
                    ),
                    cx,
                );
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
            target: target("body", "first", None),
            action_id: "send".to_owned(),
            revision: Some(3),
            outcome: ContentOutcome::Unknown,
            message: None,
        }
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
            receipt.target = target("body", &format!("other-{id}"), None);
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
