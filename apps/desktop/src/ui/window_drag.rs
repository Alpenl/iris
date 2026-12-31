//! A press anywhere moves the window once the pointer pulls it. Whatever needs
//! the drag for itself keeps the press.
use crate::platform::window_placement as native;
use gpui::{
    App, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, Window, WindowId, px,
};
use std::cell::Cell;

/// Pointer movement that turns a press into a window move.
const DRAG_THRESHOLD: f32 = 5.;
/// Where a press ends that became a window move, outside of every element.
pub(super) const PULLED: Point<Pixels> = Point {
    x: px(-10_000.),
    y: px(-10_000.),
};

thread_local! {
    static PENDING_DRAG: Cell<Option<(WindowId, Point<Pixels>)>> = const { Cell::new(None) };
}

/// Note a press that moves the window once the pointer pulls it.
pub(super) fn grip_window(event: &MouseDownEvent, window: &Window) {
    let grip =
        (event.button == MouseButton::Left && event.click_count < 2 && !event.modifiers.modified())
            .then(|| (window.window_handle().window_id(), event.position));
    PENDING_DRAG.set(grip);
}

/// A slider, a text field or a panned photo uses this press for itself.
pub(super) fn keep_press() {
    PENDING_DRAG.set(None);
}

/// Hand a gripped press over to the system once it leaves the click distance.
pub(super) fn pull_window(event: &MouseMoveEvent, window: &mut Window, cx: &mut App) {
    if event.pressed_button != Some(MouseButton::Left) {
        PENDING_DRAG.set(None);
        return;
    }
    let Some((owner, start)) = PENDING_DRAG.get() else {
        return;
    };
    let pulled = f32::from(event.position.x - start.x).hypot(f32::from(event.position.y - start.y));
    if owner != window.window_handle().window_id() || pulled < DRAG_THRESHOLD {
        return;
    }
    PENDING_DRAG.set(None);
    if window.is_fullscreen() {
        return;
    }
    native::drag(window);
    // The system keeps the release. Without one, the button under the pointer
    // would still be pressed and act on the next click.
    window.defer(cx, |window, cx| {
        let release = MouseUpEvent {
            button: MouseButton::Left,
            position: PULLED,
            modifiers: Modifiers::default(),
            click_count: 0,
        };
        window.dispatch_event(PlatformInput::MouseUp(release), cx);
    });
}
