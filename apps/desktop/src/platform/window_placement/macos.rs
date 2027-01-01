use super::{Apply, FAILED, WindowLight};
use gpui::{Bounds, Pixels, Window, point, px};
use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    rc::StrongPtr,
    runtime::{Class, NO, Object, Sel, YES},
    sel, sel_impl,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

// NSRect = NSPoint + NSSize on 64-bit AppKit.
#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

pub(super) type View = StrongPtr;

pub(super) fn view(window: &Window) -> Result<View, &'static str> {
    let handle = HasWindowHandle::window_handle(window).map_err(|_| FAILED)?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return Err(FAILED);
    };
    // SAFETY: GPUI's foreground AppKit handle is a live NSView. Keep it
    // retained until this single non-yielding operation finishes.
    Ok(unsafe { StrongPtr::retain(handle.ns_view.as_ptr().cast()) })
}

pub(super) fn prepare(window: &Window, bounds: Bounds<Pixels>) -> Result<Apply, &'static str> {
    let view = view(window)?;
    Ok(Box::new(move || {
        // SAFETY: On the main thread the retained view is queried again for
        // its current window. A detached view cannot target another window.
        unsafe {
            let win: *mut Object = msg_send![*view, window];
            if win.is_null() {
                return Err(FAILED);
            }
            let screen: *mut Object = msg_send![win, screen];
            if screen.is_null() {
                return Err(FAILED);
            }
            let frame: Rect = msg_send![screen, frame];
            let height = f64::from(f32::from(bounds.size.height));
            // GPUI 0.3 AppKit uses the selected screen's upper-left origin,
            // whereas NSWindow accepts the global lower-left frame origin.
            let target = Rect {
                x: frame.x + f64::from(f32::from(bounds.origin.x)),
                y: frame.y + frame.height - f64::from(f32::from(bounds.origin.y)) - height,
                width: f64::from(f32::from(bounds.size.width)),
                height,
            };
            let _: () = msg_send![win,setFrame:target display:YES];
            Ok(())
        }
    }))
}

pub(super) fn minimized(view: &View) -> bool {
    // SAFETY: Main thread, and messaging a missing window answers NO.
    unsafe {
        let win: *mut Object = msg_send![**view, window];
        let away: objc::runtime::BOOL = msg_send![win, isMiniaturized];
        away != NO
    }
}

pub(super) fn behind(view: &View, front: &View) {
    const BELOW: isize = -1;
    // SAFETY: Main thread. Both retained views are asked for their current
    // window, and a closed one is left alone.
    unsafe {
        let win: *mut Object = msg_send![**view, window];
        let front: *mut Object = msg_send![**front, window];
        if !win.is_null() && !front.is_null() {
            let number: isize = msg_send![front, windowNumber];
            let _: () = msg_send![win, orderWindow: BELOW relativeTo: number];
        }
    }
}

/// Leaves the screen without a second tile in the Dock.
pub(super) fn hide(view: &View) {
    // SAFETY: Main thread, and messaging a missing window is a no-op.
    unsafe {
        let win: *mut Object = msg_send![**view, window];
        let nil: *mut Object = std::ptr::null_mut();
        let _: () = msg_send![win, orderOut: nil];
    }
}

pub(super) fn show(view: &View) {
    // SAFETY: Main thread, and messaging a missing window is a no-op.
    unsafe {
        let win: *mut Object = msg_send![**view, window];
        let nil: *mut Object = std::ptr::null_mut();
        let _: () = msg_send![win, orderFront: nil];
    }
}

pub(super) fn pin(window: &Window, previous: Option<isize>) -> Result<Option<isize>, &'static str> {
    const FLOATING: isize = 3;
    let view = view(window)?;
    // SAFETY: NSWindow level is NSInteger. Only change stacking order on
    // this Space: joining every Space would alter fullscreen behavior.
    unsafe {
        let win: *mut Object = msg_send![*view, window];
        if win.is_null() {
            return Err(FAILED);
        }
        let old: isize = msg_send![win, level];
        let desired = previous.unwrap_or_else(|| old.max(FLOATING));
        let _: () = msg_send![win,setLevel:desired];
        let actual: isize = msg_send![win, level];
        if actual != desired {
            return Err(FAILED);
        }
        Ok(previous.is_none().then_some(old))
    }
}

pub(super) fn align_lights(window: &Window, height: f32) {
    const CLOSE: usize = 0;
    if window.is_fullscreen() {
        return;
    }
    let Ok(view) = view(window) else {
        return;
    };
    // SAFETY: The retained view belongs to the live window on the main
    // thread. The button is checked before it is measured.
    let light = unsafe {
        let win: *mut Object = msg_send![*view, window];
        if win.is_null() {
            return;
        }
        let close: *mut Object = msg_send![win, standardWindowButton: CLOSE];
        if close.is_null() {
            return;
        }
        let frame: Rect = msg_send![close, frame];
        frame
    };
    let inset = |size: f64| px(((height - size as f32) / 2.).max(0.));
    let to = point(inset(light.width), inset(light.height));
    if px(light.x as f32) != to.x || px(light.y as f32) != to.y {
        window.set_traffic_light_position(to);
    }
}

/// GPUI 0.3 holds its window lock across this AppKit call, and the move
/// notifications inside it wait for the same lock. Call AppKit directly.
pub(super) fn drag(window: &Window) {
    const LEFT_DOWN: usize = 1;
    const LEFT_DRAGGED: usize = 6;
    let Ok(view) = view(window) else {
        return;
    };
    // SAFETY: Main thread. The retained window outlives a nested event loop,
    // and AppKit accepts only a left press or drag of this same window.
    unsafe {
        let win: *mut Object = msg_send![*view, window];
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let event: *mut Object = msg_send![app, currentEvent];
        if win.is_null() || event.is_null() {
            return;
        }
        let kind: usize = msg_send![event, type];
        let source: *mut Object = msg_send![event, window];
        if matches!(kind, LEFT_DOWN | LEFT_DRAGGED) && source == win {
            let win = StrongPtr::retain(win);
            let _: () = msg_send![*win, performWindowDragWithEvent: event];
        }
    }
}

pub(super) fn show_lights(window: &Window, visible: bool) {
    let Ok(view) = view(window) else {
        return;
    };
    // SAFETY: The retained view belongs to the live window on the main
    // thread. Messaging a missing window or button is a no-op.
    unsafe {
        let win: *mut Object = msg_send![*view, window];
        for button in 0..3usize {
            let light: *mut Object = msg_send![win, standardWindowButton: button];
            let hidden: objc::runtime::BOOL = msg_send![light, isHidden];
            if (hidden != NO) == visible {
                let _: () = msg_send![light, setHidden: if visible { NO } else { YES }];
            }
        }
    }
}

/// Older plain buttons have frames taller than their visible disc.
fn diameter(width: f64, height: f64) -> f64 {
    (width.min(height) - (height - width).max(0.)).max(8.)
}

/// Where a fourth light would continue AppKit's own row.
pub(super) fn next_light(window: &Window) -> Option<WindowLight> {
    const MINIMIZE: usize = 1;
    const ZOOM: usize = 2;
    let view = view(window).ok()?;
    // SAFETY: The retained view belongs to the live window on the main
    // thread. Every returned object is checked before it is measured.
    let (minimize, zoom, zoom_in_window, frame) = unsafe {
        let win: *mut Object = msg_send![*view, window];
        if win.is_null() {
            return None;
        }
        let minimize: *mut Object = msg_send![win, standardWindowButton: MINIMIZE];
        let zoom: *mut Object = msg_send![win, standardWindowButton: ZOOM];
        if minimize.is_null() || zoom.is_null() {
            return None;
        }
        let bounds: Rect = msg_send![zoom, bounds];
        let nil: *mut Object = std::ptr::null_mut();
        let in_window: Rect = msg_send![zoom, convertRect:bounds toView:nil];
        let minimize: Rect = msg_send![minimize, frame];
        let zoom: Rect = msg_send![zoom, frame];
        let frame: Rect = msg_send![win, frame];
        (minimize, zoom, in_window, frame)
    };
    let spacing = (zoom.x - minimize.x).max(16.);
    let light = WindowLight {
        center: [
            zoom_in_window.x + zoom_in_window.width / 2. + spacing,
            frame.height - zoom_in_window.y - zoom_in_window.height / 2.,
        ]
        .map(|v| v as f32),
        diameter: diameter(zoom.width, zoom.height) as f32,
        spacing: spacing as f32,
        flat: zoom.height > zoom.width,
    };
    let [x, y] = light.center;
    [x, y, light.diameter, light.spacing]
        .iter()
        .all(|v| v.is_finite())
        .then_some(light)
}

/// AppKit keys the rollover by the identity of its own tracking area, so a
/// second area would not light the buttons. This event names that area and is
/// only ever handed to the view that owns it.
fn rollover_event() -> Option<&'static Class> {
    extern "C" fn area(event: &Object, _: Sel) -> *mut Object {
        // SAFETY: The class below declares this ivar with this type.
        unsafe { *event.get_ivar("irisArea") }
    }
    extern "C" fn kind(event: &Object, _: Sel) -> usize {
        // SAFETY: The class below declares this ivar with this type.
        unsafe { *event.get_ivar("irisKind") }
    }
    static CLASS: std::sync::OnceLock<Option<&Class>> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut decl = ClassDecl::new("IrisLightRolloverEvent", class!(NSEvent))?;
        decl.add_ivar::<*mut Object>("irisArea");
        decl.add_ivar::<usize>("irisKind");
        // SAFETY: Both functions match the NSEvent getters they override.
        unsafe {
            decl.add_method(
                sel!(trackingArea),
                area as extern "C" fn(&Object, Sel) -> *mut Object,
            );
            decl.add_method(sel!(type), kind as extern "C" fn(&Object, Sel) -> usize);
        }
        Some(decl.register())
    })
}

/// Matches the group of three, never the zoom button's own menu area.
fn covers_lights(area: Rect, close: Rect, zoom: Rect) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() <= 0.5;
    near(area.x, close.x)
        && near(area.y, close.y)
        && near(area.height, close.height)
        && near(area.width, zoom.x + zoom.width - close.x)
}

/// Extends the native rollover over the fourth light.
pub(super) fn hover_lights(window: &Window, inside: bool) {
    const CLOSE: usize = 0;
    const ZOOM: usize = 2;
    const ENTERED: usize = 8;
    const EXITED: usize = 9;
    const TRACKS_ENTER_EXIT: usize = 1;
    let Ok(view) = view(window) else {
        return;
    };
    // SAFETY: Main thread. Every returned object is checked, and the event
    // and its area stay retained across the synchronous call.
    unsafe {
        let win: *mut Object = msg_send![*view, window];
        if win.is_null() {
            return;
        }
        let close: *mut Object = msg_send![win, standardWindowButton: CLOSE];
        let zoom: *mut Object = msg_send![win, standardWindowButton: ZOOM];
        if close.is_null() || zoom.is_null() {
            return;
        }
        let bar: *mut Object = msg_send![close, superview];
        let zoom_bar: *mut Object = msg_send![zoom, superview];
        if bar.is_null() || bar != zoom_bar {
            return;
        }
        let first: Rect = msg_send![close, frame];
        let last: Rect = msg_send![zoom, frame];
        // AppKit can keep the old area after GPUI moves the buttons.
        if inside {
            let _: () = msg_send![bar, updateTrackingAreas];
        }
        let areas: *mut Object = msg_send![bar, trackingAreas];
        let count: usize = msg_send![areas, count];
        for index in 0..count {
            let area: *mut Object = msg_send![areas, objectAtIndex: index];
            let owner: *mut Object = msg_send![area, owner];
            let options: usize = msg_send![area, options];
            let rect: Rect = msg_send![area, rect];
            if owner != bar || options & TRACKS_ENTER_EXIT == 0 || !covers_lights(rect, first, last)
            {
                continue;
            }
            let Some(class) = rollover_event() else {
                return;
            };
            let event: *mut Object = msg_send![class, new];
            if event.is_null() {
                return;
            }
            let _event = StrongPtr::new(event);
            let _area = StrongPtr::retain(area);
            (*event).set_ivar("irisArea", area);
            (*event).set_ivar("irisKind", if inside { ENTERED } else { EXITED });
            if inside {
                let _: () = msg_send![bar, mouseEntered: event];
            } else {
                let _: () = msg_send![bar, mouseExited: event];
            }
            (*event).set_ivar("irisArea", std::ptr::null_mut::<Object>());
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Rect;

    #[test]
    fn rollover_skips_the_zoom_menu_area() {
        let rect = |x, width| Rect {
            x,
            y: 9.,
            width,
            height: 14.,
        };
        let (close, zoom) = (rect(9., 14.), rect(55., 14.));
        assert!(super::covers_lights(rect(9., 60.), close, zoom));
        assert!(!super::covers_lights(zoom, close, zoom));
    }

    #[test]
    fn light_diameter_matches_square_and_tall_button_frames() {
        assert_eq!(super::diameter(14., 14.), 14.);
        assert_eq!(super::diameter(14., 16.), 12.);
    }
}
