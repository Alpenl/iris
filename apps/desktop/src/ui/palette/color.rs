//! Mounted by the settings palette. Reuse its live row identities, keyboard
//! navigation, busy focus handoff and the player's horizontal track.
use super::{Desktop, Item, Page};
use crate::ui::{
    controls::fraction,
    kit::{self, ControlState},
    video::color::{Axis, Choice, Target},
};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, AnyElement, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, Orientation, Pixels, Role, Window, div, prelude::*, px, rgba,
};
use iris_app::Action;
use std::{cell::Cell, rc::Rc};

#[cfg(test)]
mod tests;

#[derive(Clone)]
struct Slider {
    focus: FocusHandle,
    axis: Axis,
    target: Target,
}

impl Slider {
    // A retained pointer or accessibility callback cannot target a row
    // remounted by search, a different track, or a newer confirmed value.
    fn live(&self, view: &Desktop, cx: &Context<Desktop>) -> bool {
        let choice = Choice::Slider(self.axis);
        view.color_target() == Some(self.target)
            && view.live_row(&self.focus, cx) == Some(Item::Color(choice))
            && view.color_control(choice).enabled()
    }

    fn set(&self, view: &mut Desktop, value: i8, window: &mut Window, cx: &mut Context<Desktop>) {
        if self.live(view, cx) {
            view.send_color(
                self.target,
                Choice::Slider(self.axis),
                Some(value),
                window,
                cx,
            );
        }
    }
}

impl Desktop {
    pub(super) fn color_target(&self) -> Option<Target> {
        self.colors
            .target(self.video_owner(Page::Color), self.player.state())
    }

    pub(super) fn color_control(&self, choice: Choice) -> ControlState {
        self.colors
            .control(self.color_target(), choice, self.appearance)
    }

    pub(in crate::ui) fn permits_color(&self, action: Action) -> bool {
        self.color_target()
            .is_some_and(|target| self.colors.permits(target, action))
    }

    fn send_color(
        &mut self,
        target: Target,
        choice: Choice,
        value: Option<i8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = self.colors.request(target, choice, value) else {
            return;
        };
        self.perform(action, cx);
        if self.colors.sent() {
            self.wait_for_video(window, cx);
        }
        cx.notify();
    }

    pub(super) fn select_color(
        &mut self,
        choice: Choice,
        origin: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.color_target() else {
            return;
        };
        if !self.color_control(choice).enabled() {
            return;
        }
        if matches!(choice, Choice::Slider(_)) {
            // Enter from the search box focuses the matched slider without
            // changing its value. Arrow input in the search field stays text.
            window.focus(origin, cx);
        } else {
            self.send_color(target, choice, None, window, cx);
        }
    }

    pub(super) fn color_row(
        &self,
        choice: Choice,
        focus: &FocusHandle,
        selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let target = self.color_target();
        let state = self.colors.control(target, choice, a);
        if let Choice::Slider(axis) = choice {
            return self.color_slider(focus, axis, target, state, selected, cx);
        }
        let origin = focus.clone();
        kit::row(
            a,
            kit::Row {
                id: choice.id().into(),
                name: choice.name(a).into(),
                hint: "".into(),
                state,
            },
            focus,
            cx,
            move |view, window, cx| {
                if target.is_some() && target == view.color_target() {
                    view.activate_row(&origin, window, cx);
                }
            },
        )
        .min_h(px((f32::from(t.row_h) + 6.).round()))
        .when(selected, |v| v.bg(t.selected).border_color(t.accent))
        .into_any_element()
    }

    fn color_slider(
        &self,
        focus: &FocusHandle,
        axis: Axis,
        target: Option<Target>,
        state: ControlState,
        selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let choice = Choice::Slider(axis);
        let a = self.appearance;
        let t = a.tokens();
        let enabled = state.enabled();
        let id = choice.id();
        let label = choice.name(a);
        let description = state.reason().unwrap_or_else(|| {
            a.label(
                "左右键调整 1，配合 Shift 调整 10。",
                "Left or Right changes by 1. Hold Shift for 10.",
            )
        });
        let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measured = bounds.clone();
        let row_h = px((f32::from(t.row_h) + 6.).round());
        let mut row = div()
            .on_children_prepainted(move |children, _, _| {
                if let Some(track) = children.get(1) {
                    measured.set(*track);
                }
            })
            .id(focus)
            .role(Role::Slider)
            .accessibility_id(id)
            .aria_label(label)
            .aria_description(description)
            .aria_min_numeric_value(-100.)
            .aria_max_numeric_value(100.)
            .aria_numeric_value_step(1.)
            .aria_orientation(Orientation::Horizontal)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .px(px(10.))
            .h(row_h)
            .rounded(t.r_sm)
            .border_1()
            .border_color(if selected { t.accent } else { rgba(0) })
            .text_size(t.text_md)
            .text_color(if enabled { t.text } else { t.text_dim })
            .when(selected, |v| v.bg(t.selected))
            .when(!enabled, |v| v.opacity(0.55))
            .child(div().w(px(100.)).truncate().child(label));
        if let Some(target) = target {
            let value = axis.value(target.values);
            let progress = (f32::from(value) + 100.) / 200.;
            let adjusted = value != 0;
            row = row
                .aria_numeric_value(f64::from(value))
                .group(id)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .h_full()
                        .child(kit::track(a, id, progress, enabled)),
                )
                .child(
                    div().w(px(48.)).flex().justify_end().child(
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(t.r_xs)
                            .bg(if selected { t.surface } else { t.bg })
                            .border_1()
                            .border_color(if adjusted { t.accent } else { t.line })
                            .font_family(a.mono())
                            .text_size(t.text_xs)
                            .text_color(if adjusted { t.accent } else { t.text_muted })
                            .whitespace_nowrap()
                            .child(value.to_string()),
                    ),
                );
        } else {
            row = row.child(
                div()
                    .flex_1()
                    .truncate()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(description),
            );
        }
        let Some(target) = target.filter(|_| enabled) else {
            return row
                .a11y_synthetic_children(move |tree| {
                    tree.parent_node().set_disabled();
                    if state.busy.is_some() {
                        tree.parent_node().set_busy();
                    }
                })
                .into_any_element();
        };
        let slider = Slider {
            focus: focus.clone(),
            axis,
            target,
        };
        let pointer = slider.clone();
        let keyboard = slider.clone();
        let current = axis.value(target.values);
        row = row
            .track_focus(focus)
            .cursor_pointer()
            .when(!selected, |v| v.hover(move |s| s.bg(t.hover)))
            .focus_visible(move |s| s.border_color(t.accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if !pointer.live(view, cx) {
                        return;
                    }
                    window.focus(&pointer.focus, cx);
                    let track = bounds.get();
                    if track.contains(&event.position)
                        && let Some(value) =
                            fraction(event.position.x, track).and_then(Axis::position)
                    {
                        pointer.set(view, value, window, cx);
                    }
                }),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                let mods = key.modifiers;
                if !mods.platform
                    && !mods.control
                    && !mods.alt
                    && let Some(value) = Axis::key(&key.key, current, mods.shift)
                {
                    keyboard.set(view, value, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }));
        for (action, delta) in [
            (AccessibleAction::Increment, 1),
            (AccessibleAction::Decrement, -1),
            (AccessibleAction::SetValue, 0),
        ] {
            let weak = cx.weak_entity();
            let slider = slider.clone();
            row = row.on_a11y_action(action, move |data, window, cx| {
                let value = match (delta, data) {
                    (0, Some(ActionData::NumericValue(value))) => Axis::numeric(*value),
                    (0, _) => None,
                    _ => Some((current + delta).clamp(-100, 100)),
                };
                if let Some(value) = value {
                    let _ = weak.update(cx, |view, cx| slider.set(view, value, window, cx));
                }
            });
        }
        row.into_any_element()
    }
}
