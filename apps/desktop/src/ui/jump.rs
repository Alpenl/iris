use super::Desktop;
use super::input::{Purpose, SingleLine};
use super::kit::{self, ButtonSize, ButtonStyle, ButtonVariant};
use gpui::{
    Context, Entity, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Window, div, prelude::*,
    px,
};
use std::time::Duration;

pub(super) fn format_clock(duration: Duration) -> String {
    let total = duration.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

pub(super) struct Jump {
    field: Entity<SingleLine>,
    prior: FocusHandle,
    accept: FocusHandle,
    cancel: FocusHandle,
}

impl Desktop {
    pub(super) fn begin_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.media.as_ref().map(|player| player.id()) else {
            return;
        };
        if self.modal_open()
            || self.choosing
            || !self.player.is_current(id)
            || self.player.state().duration.is_none_or(|d| d.is_zero())
        {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let prior = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        let english = self.workspace_appearance(cx).english();
        let field = cx.new(|cx| SingleLine::new(Purpose::Time { english }, cx));
        let focus = field.read(cx).focus.clone();
        window.focus(&focus, cx);
        self.jump = Some(Jump {
            field,
            prior,
            accept: cx.focus_handle(),
            cancel: cx.focus_handle(),
        });
        cx.notify();
    }

    fn finish_jump(&mut self, accept: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(jump) = &self.jump else { return };
        let action = if accept {
            let field = jump.field.read(cx);
            if field.draft.mark.is_some() {
                return;
            }
            let action = self.player.state().jump(&field.draft.text);
            let Some(action) = action.filter(|_| field.draft.error.is_none()) else {
                let err = self
                    .workspace_appearance(cx)
                    .label("请输入范围内的有效时间", "Enter a valid time in range");
                let focus = field.focus.clone();
                window.focus(&focus, cx);
                jump.field.update(cx, |field, cx| {
                    field.draft.error.get_or_insert(err);
                    cx.notify();
                });
                return;
            };
            Some(action)
        } else {
            None
        };
        if let Some(jump) = self.jump.take() {
            window.focus(&jump.prior, cx);
        }
        if let Some(action) = action {
            self.perform(action, cx);
        }
        cx.notify();
    }

    pub(super) fn jump_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(jump) = &self.jump else { return };
        let Some(input) = self.active_input(cx) else {
            return;
        };
        if input.draft.mark.is_some() {
            return;
        }
        let key = &event.keystroke;
        match key.key.as_str() {
            "tab" => {
                let handles = [&input.focus, &jump.cancel, &jump.accept];
                let index = handles
                    .iter()
                    .position(|h| h.is_focused(window))
                    .unwrap_or(0);
                let next = if key.modifiers.shift {
                    index + 2
                } else {
                    index + 1
                };
                let focus = handles[next % handles.len()].clone();
                window.focus(&focus, cx);
            }
            "escape" => self.finish_jump(false, window, cx),
            "enter" if input.focus.is_focused(window) && !event.is_held => {
                self.finish_jump(true, window, cx)
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn jump_overlay(&self, jump: &Jump, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let total = self
            .player
            .state()
            .duration
            .map_or_else(|| "--:--".to_owned(), format_clock);
        let field_id = jump.field.entity_id();
        let title = a.label("跳转到指定时间", "Jump to time");
        let button = |yes: bool| {
            let (id, name, focus, variant) = if yes {
                (
                    "jump-accept",
                    a.label("跳转", "Jump"),
                    &jump.accept,
                    ButtonVariant::Primary,
                )
            } else {
                (
                    "jump-cancel",
                    a.label("取消", "Cancel"),
                    &jump.cancel,
                    ButtonVariant::Secondary,
                )
            };
            kit::style_button(
                super::controls::command_button(id, name, focus, cx, move |view, window, cx| {
                    if view
                        .jump
                        .as_ref()
                        .is_some_and(|jump| jump.field.entity_id() == field_id)
                    {
                        view.finish_jump(yes, window, cx);
                    }
                }),
                ButtonStyle::new(variant, ButtonSize::Md),
                t,
            )
            .child(name)
        };
        let scale = t.ui_scale.max(1.);
        kit::modal_backdrop("jump-backdrop", px(0.), t)
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| {
                    if view
                        .jump
                        .as_ref()
                        .is_some_and(|jump| jump.field.entity_id() == field_id)
                    {
                        view.finish_jump(false, window, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                // Reopening must not retarget a retained system action
                // from the previous dialog to a new field or button.
                kit::modal_card(
                    ("jump", field_id),
                    title,
                    (380. * scale).round(),
                    (420. * scale).round(),
                    false,
                    t,
                )
                .font_family(t.font_ui)
                .text_size(t.text_md)
                .text_color(t.text)
                .p(px(20.))
                .gap(px(14.))
                .child(
                    kit::ellipsis_text(title)
                        .w_full()
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_lg),
                )
                .child(
                    kit::hstack(8.)
                        .w_full()
                        .flex_none()
                        .items_start()
                        .child(div().flex_1().min_w_0().child(jump.field.clone()))
                        .child(
                            // As tall as the field, so the two read as one line.
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .h(t.control_h_md + px(4.))
                                .font_family(t.font_mono)
                                .text_color(t.text_dim)
                                .child(format!("/ {total}")),
                        ),
                )
                .child(
                    kit::hstack(8.)
                        .flex_none()
                        .justify_end()
                        .child(button(false))
                        .child(button(true)),
                ),
            )
    }

    pub(crate) fn active_input<'a>(&self, cx: &'a gpui::App) -> Option<&'a SingleLine> {
        Some(self.jump.as_ref()?.field.read(cx))
    }
}
