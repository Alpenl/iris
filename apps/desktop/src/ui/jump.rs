use super::Desktop;
use super::input::{Purpose, SingleLine};
use super::kit::{self, ButtonSize, ButtonStyle, ButtonVariant};
use gpui::{
    AccessibleAction, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, Role, Window, div,
    prelude::*, px,
};
use std::time::Duration;

fn format_clock(duration: Duration) -> String {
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
        let field = cx.new(|cx| SingleLine::new(Purpose::Time, cx));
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
                let focus = field.focus.clone();
                window.focus(&focus, cx);
                jump.field.update(cx, |field, cx| {
                    field.draft.error.get_or_insert("请输入范围内的有效时间");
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
        let state = self.player.state();
        let pos_text = format_clock(state.position);
        let dur_text = state
            .duration
            .map_or_else(|| "--:--".to_owned(), format_clock);
        let field_id = jump.field.entity_id();
        let button = |yes: bool| {
            let (id, name, focus) = if yes {
                ("jump-accept", "跳转", &jump.accept)
            } else {
                ("jump-cancel", "取消", &jump.cancel)
            };
            let weak = cx.weak_entity();
            let finish = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                if view
                    .jump
                    .as_ref()
                    .is_some_and(|jump| jump.field.entity_id() == field_id)
                {
                    view.finish_jump(yes, window, cx);
                }
            };
            let variant = if yes {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            };
            kit::style_button(
                div()
                    .id(id)
                    .accessibility_id(id)
                    .role(Role::Button)
                    .aria_label(name)
                    .track_focus(focus)
                    .on_click(cx.listener(move |view, _, window, cx| finish(view, window, cx)))
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        let _ = weak.update(cx, |view, cx| finish(view, window, cx));
                    }),
                ButtonStyle::new(variant, ButtonSize::Md),
                t,
            )
            .child(name)
        };
        let scale = t.ui_scale.max(1.);
        let summary = kit::hbetween(8.)
            .w_full()
            .px(px(10.))
            .py(px(6.))
            .rounded(t.r_sm)
            .bg(t.bg)
            .border_1()
            .border_color(t.line)
            .child(
                kit::hstack(6.)
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(a.label("当前", "Current")),
                    )
                    .child(
                        div()
                            .font_family(t.font_mono)
                            .text_size(t.text_sm)
                            .text_color(t.text)
                            .child(pos_text),
                    ),
            )
            .child(
                kit::hstack(6.)
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(a.label("总计", "Total")),
                    )
                    .child(
                        div()
                            .font_family(t.font_mono)
                            .text_size(t.text_sm)
                            .text_color(t.text_muted)
                            .child(dur_text),
                    ),
            );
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
                    "跳转到指定时间",
                    (380. * scale).round(),
                    (420. * scale).round(),
                    false,
                    t,
                )
                .font_family(t.font_ui)
                .text_size(t.text_md)
                .text_color(t.text)
                .child(kit::modal_header(
                    "跳转到指定时间",
                    None,
                    Some(kit::keycap("Esc", t).into_any_element()),
                    t,
                ))
                .child(
                    div()
                        .w_full()
                        .p(px(14.))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(summary)
                        .child(jump.field.clone()),
                )
                .child(
                    kit::modal_footer(t)
                        .child(button(false))
                        .child(button(true)),
                ),
            )
    }

    pub(crate) fn active_input<'a>(&self, cx: &'a gpui::App) -> Option<&'a SingleLine> {
        Some(self.jump.as_ref()?.field.read(cx))
    }
}
