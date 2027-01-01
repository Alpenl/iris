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
use crate::ui::kit::tokens::{
    SPACE_SM, TIMELINE_ACTIVE_H, TIMELINE_HIT_H, TIMELINE_IDLE_H, with_alpha,
};
use gpui::{
    Bounds, BoxShadow, Context, Div, FocusHandle, HoverListenerMode, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Stateful, Subscription, Window, div, point, prelude::*,
    px, relative,
};
use iris_plugin_host::highlights::{Highlights, Scene};
use scrub::{Pointer, Range, Scale, Scrub};
use std::{cell::Cell, cell::RefCell, rc::Rc, sync::Arc, time::Duration};

const RAIL_CENTER_Y: f32 = TIMELINE_HIT_H * 0.5;
const LIVE_MIN_W: f32 = 64.;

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
    curve_cache: RefCell<Option<rail::CachedCurve>>,
    moments_cache: RefCell<Rc<[Duration]>>,
    _listeners: [Subscription; 6],
}

impl Timeline {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let focus = cx.focus_handle().tab_index(3).tab_stop(true);
        let jump = cx.focus_handle().tab_index(2).tab_stop(true);
        let focus_in = cx.on_focus(&focus, window, |_, _, cx| cx.notify());
        let jump_in = cx.on_focus(&jump, window, |_, _, cx| cx.notify());
        let jump_out = cx.on_blur(&jump, window, |_, _, cx| cx.notify());
        let blur = cx.on_blur(&focus, window, |view, _, cx| {
            view.cancel_preview(cx);
            cx.notify();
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
            jump,
            scrub: Scrub::default(),
            highlights: None,
            frame: None,
            tip: Default::default(),
            notes: Default::default(),
            info: None,
            curve_cache: RefCell::new(None),
            moments_cache: RefCell::new(Rc::from([])),
            _listeners: [focus_in, blur, jump_in, jump_out, activation, resize],
        }
    }

    pub(in crate::ui) fn clear(&mut self) {
        self.scrub.cancel();
        self.highlights = None;
        self.frame = None;
        self.notes = Default::default();
        self.info = None;
        *self.curve_cache.borrow_mut() = None;
        *self.moments_cache.borrow_mut() = Rc::from([]);
    }

    pub(super) fn pressing(&self) -> bool {
        self.scrub.pressed()
    }

    pub(in crate::ui) fn active(&self, window: &Window) -> bool {
        self.focus.is_focused(window) || self.jump.is_focused(window) || self.pressing()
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

    pub(super) fn live_timeline_track(&self, cx: &Context<Self>) -> Div {
        let t = self.workspace_appearance(cx).tokens();
        let r = t.timeline_end_radius();
        let live_tint = with_alpha(t.accent, 0.45);
        div()
            .relative()
            .flex_1()
            .min_w(px(LIVE_MIN_W))
            .h(t.timeline_hit)
            .flex()
            .items_center()
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(t.timeline_idle)
                    .rounded(r)
                    .overflow_hidden()
                    .bg(t.timeline_track)
                    .child(div().absolute().inset_0().rounded(r).bg(live_tint))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(SPACE_SM))
                            .rounded(r)
                            .bg(t.accent),
                    ),
            )
    }

    pub(super) fn timeline_track(
        &self,
        progress: f32,
        state: iris_app::State,
        cx: &Context<Self>,
    ) -> Div {
        let t = self.workspace_appearance(cx).tokens();
        let preview = self
            .timeline
            .scrub
            .preview
            .filter(|p| Some(p.range) == self.timeline_range());
        let active = preview.is_some();
        let rail = self.rail(state, cx);
        let crest_y = rail.curve.as_ref().map(|curve| curve.crest_y(progress));
        let track_h = if active {
            TIMELINE_ACTIVE_H
        } else {
            TIMELINE_IDLE_H
        };
        let track_r = t.timeline_end_radius();
        let scale = Scale::full(state.duration.unwrap_or_default());
        let glow = |blur: f32| {
            vec![BoxShadow {
                color: t.accent_glow.into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(blur),
                spread_radius: px(0.),
                inset: false,
            }]
        };
        let playhead = if let Some(y) = crest_y {
            let radius = if active { 4.5 } else { 3.5 };
            div()
                .absolute()
                .left(relative(progress))
                .ml(px(-radius))
                .top(relative(0.5))
                .mt(px(y - RAIL_CENTER_Y - radius))
                .size(px(radius * 2.))
                .rounded_full()
                .border_2()
                .border_color(t.timeline_fill)
                .bg(gpui::white())
                .when(active, |d| d.shadow(glow(6.)))
        } else {
            let (thumb_w, thumb_h, thumb_r) = t.timeline_thumb_geometry(active);
            div()
                .absolute()
                .left(relative(progress))
                .ml(px(-thumb_w * 0.5))
                .top(relative(0.5))
                .mt(px(-thumb_h * 0.5))
                .w(px(thumb_w))
                .h(px(thumb_h))
                .rounded(thumb_r)
                .bg(t.timeline_fill)
                .when(active, |d| d.shadow(glow(6.)))
        };

        div()
            .relative()
            .w_full()
            .h(px(track_h))
            .when(crest_y.is_none(), |track| {
                track
                    .group_hover("position", move |s| s.h(t.timeline_active))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(track_r)
                            .overflow_hidden()
                            .bg(t.timeline_track)
                            .child(rail.clone().buffered_canvas(scale)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .h_full()
                            .w(relative(progress))
                            .rounded(track_r)
                            .bg(t.timeline_fill)
                            .when(progress > 0. && (active || !t.is_light), |d| {
                                d.shadow(glow(if active { 8. } else { 4. }))
                            }),
                    )
            })
            .child(rail.clone().marks_canvas(scale, track_h))
            .when_some(preview, |track, p| {
                let (cursor_h, cursor_mt) = if crest_y.is_some() {
                    (14., -7.)
                } else {
                    let h = track_h + 4.;
                    (h, -h * 0.5)
                };
                track.child(
                    div()
                        .absolute()
                        .left(relative(p.ratio))
                        .ml(px(-1.))
                        .top(relative(0.5))
                        .mt(px(cursor_mt))
                        .w(px(2.))
                        .h(px(cursor_h))
                        .bg(t.text_muted),
                )
            })
            .child(playhead)
            .when_some(
                preview.filter(|_| self.timeline.tip.width > 0.),
                |track, p| track.child(self.timeline_tip(p, rail, state, cx)),
            )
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
                        view.tools.room(window)[0],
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
                        crate::ui::window_drag::keep_press();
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
