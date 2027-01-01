use super::*;
use accesskit::ActionData;

const STEP: f32 = 16.;

impl Desktop {
    pub(super) fn gallery_resize_key(
        &mut self,
        key: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(panel) = &self.gallery.panel else {
            return false;
        };
        let Some(seat) = self
            .gallery
            .seat(window)
            .filter(|_| panel.grip.is_focused(window))
        else {
            return false;
        };
        let right = self.gallery.right;
        let width = &mut self.gallery.width;
        match key {
            "home" => width.auto(),
            "left" | "right" => {
                let delta = if (key == "right") != right {
                    STEP
                } else {
                    -STEP
                };
                width.set(seat.width + delta, seat);
            }
            "up" => width.set(seat.width + STEP, seat),
            "down" => width.set(seat.width - STEP, seat),
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn gallery_grip(
        &self,
        panel: &Panel,
        seat: Seat,
        t: kit::ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let mount = self.gallery.mount.clone();
        let resizing = self.gallery.width.resizing();
        let mut grip = div()
            .id(&panel.grip)
            .track_focus(&panel.grip)
            .accessibility_id("gallery-width")
            .role(Role::Slider)
            .aria_label(self.appearance.label("图库宽度", "Gallery width"))
            .aria_description(self.appearance.label(
                "用方向键调整，按 Home 或双击恢复自动宽度。",
                "Use arrow keys to resize. Press Home or double-click to reset.",
            ))
            .aria_orientation(Orientation::Horizontal)
            .aria_numeric_value(f64::from(seat.width))
            .aria_min_numeric_value(f64::from(self.gallery.width.minimum))
            .aria_max_numeric_value(f64::from(seat.maximum))
            .aria_numeric_value_step(f64::from(STEP))
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(5.))
            .when(self.gallery.right, |el| el.left_0())
            .when(!self.gallery.right, |el| el.right_0())
            .occlude()
            .cursor(CursorStyle::ResizeLeftRight)
            .when(resizing, |el| el.bg(t.accent_tint))
            .when(!resizing, |el| el.hover(move |el| el.bg(t.line_strong)))
            .focus_visible(move |el| el.bg(t.accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if !view.gallery_live(&mount) {
                        return;
                    }
                    let Some(panel) = &mut view.gallery.panel else {
                        return;
                    };
                    crate::ui::window_drag::keep_press();
                    panel.preview = false;
                    window.focus(&panel.grip, cx);
                    if event.click_count == 2 {
                        view.gallery.width.auto();
                    } else if let Some(seat) = view.gallery.seat(window) {
                        view.gallery.width.begin(event.position.x.into(), seat);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        for action in [
            AccessibleAction::Increment,
            AccessibleAction::Decrement,
            AccessibleAction::SetValue,
        ] {
            let weak = cx.weak_entity();
            let mount = self.gallery.mount.clone();
            grip = grip.on_a11y_action(action, move |value, window, cx| {
                let _ = weak.update(cx, |view, cx| {
                    if !view.gallery_live(&mount) {
                        return;
                    }
                    let Some(seat) = view.gallery.seat(window) else {
                        return;
                    };
                    let desired = match (action, value) {
                        (AccessibleAction::Increment, _) => seat.width + STEP,
                        (AccessibleAction::Decrement, _) => seat.width - STEP,
                        (AccessibleAction::SetValue, Some(ActionData::NumericValue(v))) => {
                            *v as f32
                        }
                        _ => return,
                    };
                    view.gallery.width.set(desired, seat);
                    cx.notify();
                });
            });
        }
        grip
    }

    // Keep tracking after a fast pointer leaves the splitter or thumb.
    pub(super) fn gallery_drag_layer(&self, cx: &Context<Self>) -> Div {
        let mount = self.gallery.mount.clone();
        let released = mount.clone();
        let outside = mount.clone();
        div()
            .absolute()
            .inset_0()
            .occlude()
            .cursor(if self.gallery.scroll_drag.is_some() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::ResizeLeftRight
            })
            .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
                if !view.gallery.mount.same(&mount) {
                    return;
                }
                let right = view.gallery.right;
                if !event.dragging() || !view.gallery_enabled() {
                    view.gallery.cancel_drag(cx);
                } else if let Some(drag) = view.gallery.scroll_drag {
                    view.gallery.seek(drag.top(event.position.y.into()));
                    cx.notify();
                } else if view.gallery.width.drag(event.position.x.into(), right) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseUpEvent, _, cx| {
                    if !view.gallery.mount.same(&released) {
                        return;
                    }
                    if !view.gallery_enabled() {
                        view.gallery.cancel_drag(cx);
                    } else if let Some(drag) = view.gallery.scroll_drag.take() {
                        view.gallery.seek(drag.top(event.position.y.into()));
                        cx.notify();
                    } else {
                        let right = view.gallery.right;
                        view.gallery.width.drag(event.position.x.into(), right);
                        view.gallery.width.finish();
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |view, _: &MouseUpEvent, _, cx| {
                    if view.gallery.mount.same(&outside) {
                        view.gallery.cancel_drag(cx);
                    }
                }),
            )
    }
}
