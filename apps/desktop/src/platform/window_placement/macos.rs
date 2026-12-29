use super::{Apply, FAILED};
use gpui::{Bounds, Pixels, Window};
use objc::{
    msg_send,
    rc::StrongPtr,
    runtime::{Object, YES},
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
