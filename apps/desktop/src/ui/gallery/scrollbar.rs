use super::*;
use gpui::{AnyElement, App, Bounds, Pixels, Point, UniformListDecoration, WeakEntity};
use state::Thumb;
use std::ops::Range;

/// A visual handle for the list's own scroll state. The list already owns
/// keyboard focus and the native ScrollUp/ScrollDown actions.
pub(super) struct Scrollbar {
    pub view: WeakEntity<Desktop>,
    pub mount: Mount,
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
        div()
            .relative()
            .w(bounds.size.width)
            .h(bounds.size.height)
            .child(
                div()
                    .absolute()
                    .top(px(top))
                    .right(px(5.))
                    .w(px(10.))
                    .h(bounds.size.height)
                    .occlude()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            if !view.gallery_live(&mount) {
                                return;
                            }
                            let Some(panel) = &mut view.gallery.panel else {
                                return;
                            };
                            panel.preview = false;
                            window.focus(&panel.list, cx);
                            let pointer = f32::from(event.position.y);
                            let drag = thumb.grab(origin, pointer);
                            view.gallery.dock.cancel();
                            view.gallery.scroll_drag = Some(drag);
                            view.gallery.seek(drag.top(pointer));
                            cx.stop_propagation();
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .absolute()
                            .top(px(thumb.start))
                            .right(px(2.))
                            .w(px(5.))
                            .h(px(thumb.size))
                            .bg(rgb(SECONDARY)),
                    ),
            )
            .into_any_element()
    }
}
