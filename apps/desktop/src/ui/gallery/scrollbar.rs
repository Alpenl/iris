use super::*;
use gpui::{AnyElement, App, Bounds, Pixels, Point, UniformListDecoration, WeakEntity};
use state::Thumb;
use std::ops::Range;

const SCROLLBAR_GROUP: &str = "gallery-vscroll";

/// A visual handle for the list's own scroll state. The list already owns
/// keyboard focus and the native ScrollUp/ScrollDown actions.
pub(super) struct Scrollbar {
    pub view: WeakEntity<Desktop>,
    pub mount: Mount,
    pub tokens: kit::ThemeTokens,
    pub dragging: bool,
}

impl UniformListDecoration for Scrollbar {
    fn compute(
        &self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        offset: Point<Pixels>,
        height: Pixels,
        count: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        // This decoration receives the final range, including short lists
        // which fit entirely and do not need a scrollbar.
        let demand = if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
            range
        } else {
            0..0
        };
        previews::visible(self.view.clone(), self.mount.clone(), demand, window, cx);
        let top = -f32::from(offset.y);
        let Some(thumb) = Thumb::new(
            bounds.size.height.into(),
            f32::from(height) * count as f32,
            top,
        ) else {
            return div().into_any_element();
        };
        // A GPUI decoration starts at the scrolled content origin.
        let origin = f32::from(bounds.origin.y - offset.y);
        let view = self.view.clone();
        let mount = self.mount.clone();
        let t = self.tokens;
        let track = div()
            .id("gallery-vscroll-track")
            .group(SCROLLBAR_GROUP)
            .absolute()
            .top(px(top))
            .right(px(4.))
            .w(px(10.))
            .h(bounds.size.height)
            .occlude()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    if !view.gallery_live(&mount) {
                        return;
                    }
                    let Some(panel) = &view.gallery.panel else {
                        return;
                    };
                    crate::ui::window_drag::keep_press();
                    window.focus(&panel.list, cx);
                    let pointer = f32::from(event.position.y);
                    let drag = thumb.grab(origin, pointer);
                    view.gallery.scroll_drag = Some(drag);
                    view.gallery.seek(drag.top(pointer));
                    cx.stop_propagation();
                    cx.notify();
                });
            });
        let track = if self.dragging {
            track.child(
                div()
                    .absolute()
                    .top(px(thumb.start))
                    .right(px(2.))
                    .w(px(6.))
                    .h(px(thumb.size))
                    .rounded(t.r_sm)
                    .bg(t.accent),
            )
        } else {
            track
                .child(
                    div()
                        .absolute()
                        .top(px(thumb.start))
                        .right(px(2.))
                        .w(px(3.))
                        .h(px(thumb.size))
                        .rounded(t.r_sm)
                        .bg(t.line_strong)
                        .group_hover(SCROLLBAR_GROUP, |s| s.opacity(0.)),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(thumb.start))
                        .right(px(2.))
                        .w(px(6.))
                        .h(px(thumb.size))
                        .rounded(t.r_sm)
                        .bg(t.text_dim)
                        .opacity(0.)
                        .group_hover(SCROLLBAR_GROUP, |s| s.opacity(1.)),
                )
        };
        div()
            .relative()
            .w(bounds.size.width)
            .h(bounds.size.height)
            .child(track)
            .into_any_element()
    }
}

impl Desktop {
    /// Keep tracking after a fast pointer leaves the thumb.
    pub(in crate::ui) fn gallery_drag_layer(&self, cx: &Context<Self>) -> Option<Div> {
        self.gallery.scroll_drag?;
        let mount = self.gallery.mount.clone();
        let released = mount.clone();
        let outside = mount.clone();
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .cursor(CursorStyle::ClosedHand)
                .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
                    if !view.gallery.mount.same(&mount) {
                        return;
                    }
                    if !event.dragging() || !view.gallery_enabled() {
                        view.gallery.cancel_drag(cx);
                    } else if let Some(drag) = view.gallery.scroll_drag {
                        view.gallery.seek(drag.top(event.position.y.into()));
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
                ),
        )
    }
}
