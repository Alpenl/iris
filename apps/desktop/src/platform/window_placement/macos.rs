use super::{Apply, FAILED, WindowLight};
use gpui::{Bounds, Pixels, Window, point, px};
use objc::{
    msg_send,
    rc::StrongPtr,
    runtime::{NO, Object, YES},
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

fn view(window: &Window) -> Result<StrongPtr, &'static str> {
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
        flat: zoom.height > zoom.width,
    };
    let [x, y] = light.center;
    [x, y, light.diameter]
        .iter()
        .all(|v| v.is_finite())
        .then_some(light)
}

#[cfg(test)]
mod tests {
    #[test]
    fn light_diameter_matches_square_and_tall_button_frames() {
        assert_eq!(super::diameter(14., 14.), 14.);
        assert_eq!(super::diameter(14., 16.), 12.);
    }
}
