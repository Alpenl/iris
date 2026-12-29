//! A window-local draft. Only the reviewed text crosses the save boundary.
mod export;

use super::{
    ACCENT, Desktop, HOVER, LINE, SECONDARY,
    controls::command_button,
    input::{Purpose, SingleLine},
};
use export::SaveError;
use gpui::{
    ClipboardItem, Context, Entity, FocusHandle, KeyDownEvent, PathPromptOptions, Role,
    ScrollHandle, Window, div, prelude::*, px, rgb, rgba,
};
use iris_app::{FeedbackError, FeedbackPreview, Phase};
use std::sync::Arc;

const PROMPT: &str = "仅导出以上文字到 iris-feedback.txt，不上传。";

pub(super) struct Feedback {
    field: Entity<SingleLine>,
    prior: gpui::WeakFocusHandle,
    owner: Option<iris_app::LoadId>,
    back: FocusHandle,
    next: FocusHandle,
    review: Option<Review>,
}

struct Review {
    preview: Arc<FeedbackPreview>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    status: &'static str,
    busy: bool,
}

impl Desktop {
    pub(super) fn begin_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.help_focus.clone())
            .downgrade();
        let field = cx.new(|cx| SingleLine::new(Purpose::Feedback, cx));
        window.focus(&field.read(cx).focus.clone(), cx);
        self.feedback = Some(Feedback {
            field,
            prior,
            owner: self.command_owner(),
            back: cx.focus_handle(),
            next: cx.focus_handle(),
            review: None,
        });
        cx.notify();
    }

    fn feedback_action(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.feedback.as_mut() else {
            return;
        };
        if self.player.phase() == Phase::Closed || dialog.review.as_ref().is_some_and(|r| r.busy) {
            return;
        }
        if let Some(review) = &mut dialog.review {
            if forward {
                review.busy = true;
                review.status = "正在选择导出文件夹…";
                let preview = review.preview.clone();
                self.export_feedback(preview, window, cx);
                cx.notify();
                return;
            }
            dialog.review = None;
            window.focus(&dialog.field.read(cx).focus.clone(), cx);
        } else if forward {
            let field = dialog.field.read(cx);
            if field.draft.mark.is_some() {
                return;
            }
            if field.draft.error.is_some() {
                window.focus(&field.focus.clone(), cx);
                return;
            }
            let preview = match FeedbackPreview::new(&field.draft.text) {
                Ok(preview) => preview,
                Err(error) => {
                    window.focus(&field.focus.clone(), cx);
                    dialog.field.update(cx, |field, cx| {
                        field.draft.error = Some(match error {
                            FeedbackError::Empty => "请先填写反馈内容",
                            FeedbackError::TooLong => "反馈最多 4,000 字",
                            FeedbackError::PrivateDetails => {
                                "请移除路径、网址、联系方式或凭据后再预览"
                            }
                        });
                        cx.notify();
                    });
                    return;
                }
            };
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            dialog.review = Some(Review {
                preview: Arc::new(preview),
                focus,
                scroll: ScrollHandle::new(),
                status: PROMPT,
                busy: false,
            });
        } else {
            let prior = dialog.prior.upgrade();
            let owner = dialog.owner;
            self.feedback = None;
            let prior = prior.filter(|_| owner == self.command_owner());
            window.focus(prior.as_ref().unwrap_or(&self.help_focus), cx);
            cx.notify();
            return;
        }
        // A retained preview action must never become a save action.
        dialog.back = cx.focus_handle();
        dialog.next = cx.focus_handle();
        cx.notify();
    }

    fn pending_review(&mut self, preview: &Arc<FeedbackPreview>) -> Option<&mut Review> {
        if self.player.phase() == Phase::Closed {
            return None;
        }
        self.feedback
            .as_mut()?
            .review
            .as_mut()
            .filter(|r| r.busy && Arc::ptr_eq(&r.preview, preview))
    }

    fn export_feedback(
        &self,
        preview: Arc<FeedbackPreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("导出到此文件夹".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let status = match picked.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if !view
                        .update(cx, |view, cx| {
                            let Some(review) = view.pending_review(&preview) else {
                                return false;
                            };
                            review.status = "正在导出…";
                            cx.notify();
                            true
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let body = preview.clone();
                    match cx
                        .background_executor()
                        .spawn(async move { export::save(&paths[0], &body) })
                        .await
                    {
                        Ok(()) => "已在所选文件夹中新建 iris-feedback.txt，未上传。",
                        Err(SaveError::Exists) => "iris-feedback.txt 已存在，请选择其他文件夹。",
                        Err(SaveError::Unavailable) => "无法保存，请选择可写的本地文件夹。",
                    }
                }
                Ok(Ok(None)) => PROMPT,
                _ => "无法选择导出文件夹，请重试。",
            };
            let _ = view.update(cx, |view, cx| {
                if let Some(review) = view.pending_review(&preview) {
                    review.busy = false;
                    review.status = status;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn feedback_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &self.feedback else { return };
        let field = dialog.field.read(cx);
        let review = dialog.review.as_ref();
        if review.is_none() && field.draft.mark.is_some() {
            return;
        }
        let primary = review.map_or(&field.focus, |r| &r.focus);
        let key = &event.keystroke;
        match key.key.as_str() {
            "tab" => {
                let handles = [primary, &dialog.back, &dialog.next];
                let index = handles
                    .iter()
                    .position(|h| h.is_focused(window))
                    .unwrap_or(0);
                let next = (index + if key.modifiers.shift { 2 } else { 1 }) % handles.len();
                window.focus(&handles[next].clone(), cx);
            }
            "escape" if !event.is_held => self.feedback_action(false, window, cx),
            "enter" if review.is_none() && field.focus.is_focused(window) && !event.is_held => {
                self.feedback_action(true, window, cx)
            }
            _ => {
                let Some(review) = review else { return };
                let mut offset = review.scroll.offset();
                match key.key.as_str() {
                    "up" => offset.y += px(20.),
                    "down" => offset.y -= px(20.),
                    "pageup" => offset.y += px(80.),
                    "pagedown" => offset.y -= px(80.),
                    "home" => offset.y = px(0.),
                    "end" => offset.y = -review.scroll.max_offset().y,
                    "c" if key.modifiers.platform || key.modifiers.control => {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            review.preview.text().to_owned(),
                        ));
                    }
                    _ => return,
                }
                review.scroll.set_offset(offset);
                cx.notify();
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn feedback_overlay(
        &self,
        dialog: &Feedback,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let review = dialog.review.as_ref();
        let busy = review.is_some_and(|r| r.busy);
        let button = |forward: bool| {
            let (id, label, focus) = match (review.is_some(), forward) {
                (false, false) => ("feedback-cancel", "取消", &dialog.back),
                (false, true) => ("feedback-preview", "预览", &dialog.next),
                (true, false) => ("feedback-edit", "返回修改", &dialog.back),
                (true, true) => ("feedback-export", "选择文件夹并导出", &dialog.next),
            };
            let step = dialog.next.clone();
            command_button(id, label, focus, cx, move |view, window, cx| {
                if view.feedback.as_ref().is_some_and(|d| d.next == step) {
                    view.feedback_action(forward, window, cx);
                }
            })
            .border_1()
            .border_color(rgb(LINE))
            .px(px(12.))
            .py(px(5.))
            .when(forward, |v| v.bg(rgb(ACCENT)).text_color(rgb(0x121212)))
            .when(busy, |v| {
                v.opacity(0.55)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .when(!busy, |v| {
                v.cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(0xffffff)))
            })
            .focus_visible(|v| v.border_color(rgb(0xffffff)))
            .child(label)
        };
        let (title, content) = if let Some(review) = review {
            let text = review.preview.text().to_owned();
            let body = div()
                .id("feedback-body")
                .track_focus(&review.focus)
                .role(Role::Document)
                .accessibility_id("feedback-body")
                .aria_label("导出内容")
                .aria_value(text.clone())
                .track_scroll(&review.scroll)
                .overflow_y_scroll()
                .h(px(100.))
                .p(px(6.))
                .bg(rgb(0x101113))
                .border_1()
                .border_color(rgb(LINE))
                .focus_visible(|s| s.border_color(rgb(ACCENT)))
                .child(text);
            let status = div()
                .id("feedback-status")
                .role(Role::Status)
                .aria_label(review.status)
                .text_color(rgb(SECONDARY))
                .child(review.status);
            ("反馈预览", div().child(body).child(status))
        } else {
            let help = div()
                .text_size(px(12.))
                .text_color(rgb(SECONDARY))
                .child("发行说明见 GitHub 的 Alpenl/iris → Releases。")
                .child("安全问题请通过 Security → Report a vulnerability 私密报告。");
            let editor = div()
                .child("无需登录。仅在本窗编辑，关闭即丢弃，不会自动发送。")
                .child(dialog.field.clone())
                .child(help);
            ("帮助与反馈", editor)
        };
        let actions = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(button(false))
            .child(button(true));
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .bg(rgba(0x00000066))
            .child(
                div()
                    .id(("feedback", dialog.field.entity_id()))
                    .role(Role::Dialog)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                    .aria_label(title)
                    .w(px(406.))
                    .flex()
                    .flex_col()
                    .p(px(16.))
                    .gap(px(10.))
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(0x191a1d))
                    .child(title)
                    .child(content.flex().flex_col().gap(px(8.)))
                    .child(actions),
            )
    }
}
