//! Host-owned decisions above plugin surfaces, shared with detached panels.
//! A stale press must not answer a later question, even for the same draft.
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::locale::UiLocale;

use super::{
    WindowShell,
    kit::{Button, ButtonSize, ButtonVariant, hstack, stable_element_id, vstack},
    state::ActiveOverlayLayer,
    strings::feedback,
    views::model_listener,
};
use crate::theme::{ThemeFonts, ThemeTokens};

type Action = Box<dyn FnOnce(&mut WindowShell, &mut Window, &mut Context<WindowShell>)>;

pub(super) struct Dialog {
    token: Rc<()>,
    title: String,
    message: String,
    cancel: &'static str,
    submit: &'static str,
    danger: bool,
    action: Action,
    discard: Option<Action>,
    recovery_copy: Option<Action>,
}

impl Dialog {
    pub(super) fn new(
        loc: UiLocale,
        title: impl Into<String>,
        message: impl Into<String>,
        submit: &'static str,
        action: impl FnOnce(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
    ) -> Self {
        Self {
            token: Rc::new(()),
            title: title.into(),
            message: message.into(),
            submit,
            cancel: loc.pick("取消", "Cancel"),
            danger: false,
            action: Box::new(action),
            discard: None,
            recovery_copy: None,
        }
    }

    pub(super) fn repeat(
        loc: UiLocale,
        action: impl FnOnce(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
    ) -> Self {
        let label = loc.pick("再提交一次", "Submit again");
        Self::new(
            loc,
            label,
            feedback::submission_uncertain(loc),
            label,
            action,
        )
    }

    pub(super) fn destructive(mut self, loc: UiLocale) -> Self {
        self.cancel = loc.pick("继续编辑", "Keep Editing");
        self.danger = true;
        self
    }

    pub(super) fn with_discard(
        mut self,
        loc: UiLocale,
        discard: impl FnOnce(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
    ) -> Self {
        self.cancel = loc.pick("继续编辑", "Keep Editing");
        self.discard = Some(Box::new(discard));
        self
    }

    // Revoked and unmounted editors have no toolbar to return to.
    pub(super) fn with_recovery_copy(
        mut self,
        copy: impl FnOnce(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
    ) -> Self {
        self.recovery_copy = Some(Box::new(copy));
        self
    }

    fn take_current(slot: &mut Option<Self>, token: &Rc<()>) -> Option<Self> {
        slot.take_if(|d| Rc::ptr_eq(token, &d.token))
    }

    pub(super) fn render(&self, model: &Entity<WindowShell>, cx: &App) -> AnyElement {
        let t = ThemeTokens::of(cx);
        let loc = model.read(cx).ui_locale();
        let click = |choose: fn(Self) -> Option<Action>| {
            let token = self.token.clone();
            model_listener(model, move |s, _: &gpui::ClickEvent, window, cx| {
                if s.top_overlay_layer() != Some(ActiveOverlayLayer::DocumentConfirmation) {
                    return;
                }
                let Some(dialog) = Self::take_current(&mut s.draft_dialog, &token) else {
                    return;
                };
                s.reconcile_input_focus(window, cx);
                s.notify_ui(cx);
                if let Some(action) = choose(dialog) {
                    action(s, window, cx);
                }
            })
        };
        let actions = hstack(8.)
            .w_full()
            .flex_none()
            .flex_wrap()
            .justify_end()
            .when(self.discard.is_some(), |row| {
                row.child(
                    Button::text(
                        "draft-discard",
                        loc.pick("丢掉", "Discard"),
                        ButtonVariant::Danger,
                        ButtonSize::Md,
                        t,
                    )
                    .on_click(click(|d| d.discard)),
                )
                .child(div().flex_1())
            })
            .child(
                Button::text(
                    "draft-cancel",
                    self.cancel,
                    ButtonVariant::Secondary,
                    ButtonSize::Md,
                    t,
                )
                .on_click(click(|_| None)),
            )
            .child(
                Button::text(
                    "draft-submit",
                    self.submit,
                    if self.danger {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Primary
                    },
                    ButtonSize::Md,
                    t,
                )
                .on_click(click(|d| Some(d.action))),
            );
        let body = vstack(8.).w_full().child(self.message.clone()).when(
            self.recovery_copy.is_some(),
            |body| {
                body.child(
                    Button::ghost("draft-copy", t)
                        .child(loc.pick("复制草稿", "Copy drafts"))
                        .on_click(click(|d| d.recovery_copy)),
                )
            },
        );
        card(
            Rc::as_ptr(&self.token),
            self.title.clone(),
            body,
            actions,
            t,
        )
    }
}

impl WindowShell {
    pub(super) fn show_draft_dialog(&mut self, dialog: Dialog, cx: &mut Context<Self>) {
        if self.draft_dialog.is_some() || self.has_trusted_modal() {
            return;
        }
        self.draft_dialog = Some(dialog);
        self.chrome.pending_focus_reconcile = true;
        self.notify_ui(cx);
    }
}

pub(super) fn card(
    session: impl std::hash::Hash,
    title: String,
    body: impl IntoElement,
    actions: impl IntoElement,
    t: ThemeTokens,
) -> AnyElement {
    div()
        .id(stable_element_id("draft-decision", session))
        .absolute()
        .inset_0()
        .p(px(12.))
        .occlude()
        .bg(t.scrim)
        .flex()
        .items_center()
        .justify_center()
        .font_family(ThemeFonts::builtin().ui)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(
            vstack(18.)
                .id("draft-body")
                .w(px(440.))
                .max_w_full()
                .max_h_full()
                .overflow_y_scroll()
                .bg(t.panel)
                .rounded(t.radius_lg)
                .border_1()
                .border_color(t.line_strong)
                .p(px(20.))
                .text_color(t.text)
                .child(
                    vstack(10.)
                        .flex_none()
                        .w_full()
                        .child(
                            div()
                                .text_size(t.text_lg)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text_muted)
                                .child(body),
                        ),
                )
                .child(actions),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_press_can_consume_only_the_rendered_decision_once() {
        let make = || Dialog::repeat(UiLocale::En, |_, _, _| {});
        let old = make();
        let mut slot = Some(make());
        assert!(Dialog::take_current(&mut slot, &old.token).is_none());
        let current = slot.as_ref().unwrap().token.clone();
        assert!(Dialog::take_current(&mut slot, &current).is_some());
        assert!(Dialog::take_current(&mut slot, &current).is_none());
    }
}
