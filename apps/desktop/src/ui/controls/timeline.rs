//! Pointer previews share the clock and seek action with keyboard and AX.
//! The only command issued by a pointer gesture is on release inside the hit area.
mod scrub;

use super::{ACCENT, Desktop, TEXT, fraction, time_label};
use gpui::{
    Bounds, Context, Div, FocusHandle, HoverListenerMode, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Role, Stateful, Subscription, Window, div, prelude::*,
    px, relative, rgb, rgba,
};
use scrub::{Pointer, Range, Scrub};
use std::{cell::Cell, rc::Rc};

pub(in crate::ui) struct Timeline {
    pub(in crate::ui) focus: FocusHandle,
    pub(super) jump: FocusHandle,
    scrub: Scrub,
    _listeners: [Subscription; 3],
}

impl Timeline {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let focus = cx.focus_handle().tab_index(3).tab_stop(true);
        let blur = cx.on_blur(&focus, window, |view, _, cx| {
            view.cancel_preview(cx);
        });
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.cancel_preview(cx);
            }
        });
        let resize = cx.observe_window_bounds(window, |view, _, cx| {
            view.cancel_preview(cx);
        });
        Self {
            focus,
            jump: cx.focus_handle().tab_index(2).tab_stop(true),
            scrub: Scrub::default(),
            _listeners: [blur, activation, resize],
        }
    }

    pub(in crate::ui) fn clear(&mut self) {
        self.scrub.cancel();
    }

    pub(super) fn pressing(&self) -> bool {
        self.scrub.pressed()
    }

    pub(super) fn track(&self, progress: f32) -> Div {
        let preview = self.scrub.preview;
        let active = preview.is_some();
        let position = preview.filter(|p| p.pressed).map_or(progress, |p| p.ratio);
        let thumb = if active { 6. } else { 4. };
        div()
            .relative()
            .w_full()
            .h(px(thumb))
            .bg(rgb(0x51545e))
            .child(div().h_full().w(relative(position)).bg(rgb(ACCENT)))
            .child(
                div()
                    .absolute()
                    .left(relative(position))
                    .ml(px(-thumb / 2.))
                    .top(px(-3.))
                    .w(px(thumb))
                    .h(px(thumb + 6.))
                    .rounded(px(1.))
                    .bg(rgb(ACCENT)),
            )
            .when_some(preview, |track, p| {
                let label = time_label(p.range.at(p.ratio));
                let width = label.len() as f32 * 8. + 12.;
                track
                    .when(!p.pressed, |track| {
                        track.child(
                            div()
                                .absolute()
                                .left(relative(p.ratio))
                                .ml(px(-1.))
                                .top(px(-2.))
                                .w(px(2.))
                                .h(px(10.))
                                .bg(rgb(TEXT)),
                        )
                    })
                    .when(p.width >= width, |track| {
                        track.child(
                            div()
                                .id("seek-preview")
                                .role(Role::Group)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
                                .absolute()
                                .bottom(px(14.))
                                .left(px(p.label_left(width)))
                                .w(px(width))
                                .py(px(3.))
                                .text_center()
                                .bg(rgba(0x101113ee))
                                .text_color(rgb(TEXT))
                                .child(label),
                        )
                    })
            })
    }
}

impl Desktop {
    pub(super) fn timeline_range(&self) -> Option<Range> {
        if self.modal_open() || self.choosing || self.player.state().still_image {
            return None;
        }
        Range::current(&self.player, self.media.as_ref()?.id())
    }

    pub(in crate::ui) fn cancel_preview(&mut self, cx: &mut Context<Self>) {
        if self.timeline.scrub.cancel() {
            cx.notify();
        }
    }

    pub(super) fn timeline_events(
        &self,
        element: Stateful<Div>,
        range: Range,
        bounds: Rc<Cell<Bounds<Pixels>>>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let preview =
            move |view: &mut Self, x, track: Bounds<Pixels>, event, cx: &mut Context<Self>| {
                if view.timeline_range() != Some(range) {
                    return;
                }
                if view.timeline.scrub.point(
                    event,
                    range,
                    fraction(x, track),
                    track.size.width.into(),
                ) {
                    cx.notify();
                }
            };
        let down = bounds.clone();
        let moved = bounds.clone();
        element
            .aria_keyshortcuts("ArrowLeft ArrowRight Shift+ArrowLeft Shift+ArrowRight Home End")
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                if !hovered && !view.timeline.pressing() && view.timeline_range() == Some(range) {
                    view.cancel_preview(cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if view.timeline_range() == Some(range) {
                        window.focus(&view.timeline.focus, cx);
                        preview(view, event.position.x, down.get(), Pointer::Press, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
                let pointer = match event.pressed_button {
                    None => Pointer::Hover,
                    Some(MouseButton::Left) => Pointer::Drag,
                    _ => return,
                };
                preview(view, event.position.x, moved.get(), pointer, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseUpEvent, window, cx| {
                    if view.timeline_range() != Some(range) || !view.timeline.pressing() {
                        return;
                    }
                    let ratio = fraction(event.position.x, bounds.get());
                    let target = (window.is_window_active()
                        && view.timeline.focus.is_focused(window))
                    .then_some(range);
                    if let Some(action) = view.timeline.scrub.release(target, ratio) {
                        view.perform(action, cx);
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |view, _, _, cx| {
                    if view.timeline_range() == Some(range) {
                        view.cancel_preview(cx);
                    }
                }),
            )
    }
}
