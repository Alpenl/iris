use super::input::{Purpose, SingleLine};
use super::{ACCENT, Desktop, HOVER, LINE};
use gpui::{
    AccessibleAction, Context, Entity, FocusHandle, KeyDownEvent, Role, Window, div, prelude::*,
    px, rgb, rgba,
};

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
        let button = |yes: bool| {
            let (id, name, focus) = if yes {
                ("jump-accept", "跳转", &jump.accept)
            } else {
                ("jump-cancel", "取消", &jump.cancel)
            };
            let weak = cx.weak_entity();
            let field_id = jump.field.entity_id();
            let finish = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                if view
                    .jump
                    .as_ref()
                    .is_some_and(|jump| jump.field.entity_id() == field_id)
                {
                    view.finish_jump(yes, window, cx);
                }
            };
            div()
                .id(id)
                .accessibility_id(id)
                .role(Role::Button)
                .aria_label(name)
                .track_focus(focus)
                .border_1()
                .border_color(rgb(LINE))
                .px(px(14.))
                .py(px(5.))
                .cursor_pointer()
                .when(yes, |v| v.bg(rgb(ACCENT)).text_color(rgb(0x121212)))
                .hover(|v| v.bg(rgb(HOVER)).text_color(rgb(0xffffff)))
                .focus_visible(|v| v.border_color(rgb(0xffffff)))
                .on_click(cx.listener(move |view, _, window, cx| finish(view, window, cx)))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| finish(view, window, cx));
                })
                .child(name)
        };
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
                    // Reopening must not retarget a retained system action
                    // from the previous dialog to a new field or button.
                    .id(("jump", jump.field.entity_id()))
                    .role(Role::Dialog)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                    .aria_label("跳转到指定时间")
                    .w(px(340.))
                    .flex()
                    .flex_col()
                    .p(px(16.))
                    .gap(px(12.))
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(0x191a1d))
                    .child("跳转到指定时间")
                    .child(jump.field.clone())
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(button(false))
                            .child(button(true)),
                    ),
            )
    }

    pub(crate) fn active_input<'a>(&self, cx: &'a gpui::App) -> Option<&'a SingleLine> {
        Some(self.jump.as_ref()?.field.read(cx))
    }
}
