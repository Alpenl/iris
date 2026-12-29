//! Pointer previews share the clock and seek action with keyboard and AX.
//! The only command issued by a pointer gesture is on release inside the hit area.
mod curve;
mod frames;
mod notes;
mod overlay;
mod rail;
mod scale;
mod scrub;

use super::{Desktop, fraction, time_label};
use gpui::{
    Bounds, Context, Div, FocusHandle, HoverListenerMode, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Stateful, Subscription, Window, div, prelude::*, px,
    relative, rgb,
};
use iris_plugin_host::highlights::{Highlights, Scene};
use scrub::{Pointer, Range, Scale, Scrub};
use std::{cell::Cell, rc::Rc, sync::Arc};

/// A preview card is outside the 18-pixel slider. Events bubbling from it
/// must never authorize a click or turn an out-of-bounds release into a seek.
fn on_slider(position: gpui::Point<Pixels>, track: Bounds<Pixels>) -> bool {
    let middle = track.origin.y + track.size.height * 0.5;
    track.size.width > px(0.)
        && position.x >= track.origin.x - px(1.)
        && position.x <= track.origin.x + track.size.width + px(1.)
        && (position.y - middle).abs() <= px(9.)
}

pub(in crate::ui) struct Timeline {
    /// Owned by this mount only. The authorized plugin dispatcher supplies
    /// the original load, scene and analysis, never a detached sample array.
    pub(in crate::ui) highlights: Option<(iris_app::LoadId, Scene, Highlights)>,
    pub(in crate::ui) focus: FocusHandle,
    pub(super) jump: FocusHandle,
    scrub: Scrub,
    frame: Option<frames::Request>,
    tip: scrub::Placement,
    notes: notes::Notes,
    info: Option<Arc<iris_media::TimelineInfo>>,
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
            highlights: None,
            frame: None,
            tip: Default::default(),
            notes: Default::default(),
            info: None,
            _listeners: [blur, activation, resize],
        }
    }

    pub(in crate::ui) fn clear(&mut self) {
        self.scrub.cancel();
        self.highlights = None;
        self.frame = None;
        self.notes = Default::default();
        self.info = None;
    }

    pub(super) fn pressing(&self) -> bool {
        self.scrub.pressed()
    }
}

impl Desktop {
    pub(in crate::ui) fn observe_timeline(
        &mut self,
        info: Option<Arc<iris_media::TimelineInfo>>,
        cx: &mut Context<Self>,
    ) {
        self.timeline.info = info;
        if !self.player.state().can_step_frames {
            self.timeline.frame = None;
        }
        self.refresh_markers(cx);
    }

    pub(super) fn timeline_track(
        &self,
        progress: f32,
        state: iris_app::State,
        cx: &Context<Self>,
    ) -> Div {
        let colors = self.appearance.colors();
        let preview = self
            .timeline
            .scrub
            .preview
            .filter(|p| Some(p.range) == self.timeline_range());
        let active = preview.is_some();
        let rail = self.rail(state, cx);
        let offset = rail.curve.as_ref().map(|curve| curve.offset(progress));
        let thumb = if active { 6. } else { 4. };
        div()
            .relative()
            .w_full()
            .h(px(thumb))
            .when(offset.is_none(), |track| {
                track
                    .bg(rgb(colors.track))
                    .child(div().h_full().w(relative(progress)).bg(rgb(colors.accent)))
            })
            .child(
                rail.clone()
                    .canvas(Scale::full(state.duration.unwrap_or_default())),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(progress))
                    .ml(px(-thumb / 2.))
                    .top(px(-3.))
                    .w(px(thumb))
                    .h(px(thumb + 6.))
                    .rounded(px(1.))
                    .when_some(offset, |dot, y| {
                        dot.top(px(y + thumb / 2. - 3.))
                            .ml(px(-3.))
                            .size(px(6.))
                            .rounded(px(3.))
                    })
                    .bg(rgb(colors.accent)),
            )
            .when_some(preview, |track, p| {
                track
                    .child(
                        div()
                            .absolute()
                            .left(relative(p.ratio))
                            .ml(px(-1.))
                            .top(px(-3.))
                            .w(px(2.))
                            .h(px(12.))
                            .bg(rgb(colors.text)),
                    )
                    .when(self.timeline.tip.width > 0., |track| {
                        track.child(self.timeline_tip(p, rail, state))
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
        self.timeline.frame = None;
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
        let preview = move |view: &mut Self,
                            x,
                            track: Bounds<Pixels>,
                            event,
                            window: &mut Window,
                            cx: &mut Context<Self>| {
            if view.timeline_range() != Some(range) {
                return;
            }
            if view
                .timeline
                .scrub
                .point(event, range, fraction(x, track), track.size.width.into())
            {
                if let Some(pointer) = view.timeline.scrub.preview {
                    view.timeline.tip = scrub::Placement::above(
                        pointer,
                        track.origin.x.into(),
                        track.origin.y.into(),
                        window.viewport_size().width.into(),
                    );
                }
                view.request_frame(window, cx);
                cx.notify();
            }
        };
        let down = bounds.clone();
        let mark = bounds.clone();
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
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if window.is_window_active()
                        && on_slider(event.position, mark.get())
                        && view.timeline_range() == Some(range)
                        && !view.timeline.pressing()
                    {
                        view.cancel_preview(cx);
                        view.add_current_marker(cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if view.timeline_range() == Some(range) && on_slider(event.position, down.get())
                    {
                        window.focus(&view.timeline.focus, cx);
                        if let Some(tracking) = &mut view.tracking {
                            tracking.interrupt();
                        }
                        let gesture = if event.modifiers.shift {
                            Pointer::Fine
                        } else {
                            Pointer::Press
                        };
                        preview(view, event.position.x, down.get(), gesture, window, cx);
                        view.press_marker();
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(move |view, event: &MouseMoveEvent, window, cx| {
                    let pointer = match event.pressed_button {
                        None => Pointer::Hover,
                        Some(MouseButton::Left) => Pointer::Drag,
                        _ => return,
                    };
                    preview(view, event.position.x, moved.get(), pointer, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseUpEvent, window, cx| {
                    if view.timeline_range() != Some(range) || !view.timeline.pressing() {
                        return;
                    }
                    let ratio = fraction(event.position.x, bounds.get());
                    let target = (window.is_window_active()
                        && on_slider(event.position, bounds.get())
                        && view.timeline.focus.is_focused(window))
                    .then_some(range);
                    view.timeline.frame = None;
                    let marker = view.clicked_marker(ratio);
                    if let Some(action) = view.timeline.scrub.release(target, ratio) {
                        view.perform(marker.unwrap_or(action), cx);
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
