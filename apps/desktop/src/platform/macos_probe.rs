//! Probe only this GPUI window's native AccessKit controls on the AppKit thread.
#![cfg(all(target_os = "macos", feature = "devtools"))]

use gpui::{App, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput, Window};
use objc::runtime::{BOOL, NO, Object};
use objc::{class, msg_send, sel, sel_impl};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub(crate) fn send_key(name: &str, window: &mut Window, cx: &mut App) -> Result<(), &'static str> {
    let key =
        Keystroke::parse_with_os(name, cx.platform_info().os).map_err(|_| "invalid test key")?;
    window.dispatch_event(
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: key.clone(),
            is_held: false,
            prefer_character_input: false,
        }),
        cx,
    );
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: key }), cx);
    Ok(())
}

/// The first query activates AccessKit. Retry on a later frame while the node is absent.
pub(crate) fn inspect(
    window: &Window,
    expected: &str,
    label: Option<&str>,
) -> Result<bool, &'static str> {
    query(window, expected, "AXButton", false, label, None)
}

/// A true result means AX accepted the press. Verify its effect separately and never retry it.
pub(crate) fn press(window: &Window, expected: &str) -> Result<bool, &'static str> {
    query(window, expected, "AXButton", true, None, None)
}

pub(crate) fn input(window: &Window) -> Result<bool, &'static str> {
    query(window, "seek-field", "AXTextField", false, None, None)
}

pub(crate) fn query(
    window: &Window,
    expected: &str,
    expected_role: &str,
    activate: bool,
    label: Option<&str>,
    percent: Option<u8>,
) -> Result<bool, &'static str> {
    if expected.trim().is_empty() || !window.is_a11y_enabled() {
        return Err("AX probe needs a control identifier and an accessible window");
    }
    // SAFETY: On the main thread the borrowed GPUI handle keeps its NSView alive.
    // AccessKit subclasses the window's contentView, which owns the GPUI subview.
    // Its accessibilityChildren arrays retain their PlatformNodes. All returned
    // objects are borrowed synchronously inside this pool, including during press.
    objc::rc::autoreleasepool(|| unsafe {
        let main: BOOL = msg_send![class!(NSThread), isMainThread];
        if main == NO {
            return Err("AX probe requires the main thread");
        }
        let handle = HasWindowHandle::window_handle(window).map_err(|_| "missing window handle")?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err("expected an AppKit window");
        };
        let view = appkit.ns_view.as_ptr().cast::<Object>();
        let win: *mut Object = msg_send![view, window];
        if win.is_null() {
            return Err("detached GPUI view");
        }
        let content: *mut Object = msg_send![win, contentView];
        if content.is_null() {
            return Err("missing AppKit content view");
        }
        let root: *mut Object = msg_send![content, accessibilityChildren];
        if root.is_null() || !window.is_a11y_active() {
            return Ok(false);
        }

        let mut pending = vec![root];
        let mut found = None;
        let mut remaining = 4096usize;
        while let Some(children) = pending.pop() {
            let count: usize = msg_send![children, count];
            remaining = remaining
                .checked_sub(count)
                .ok_or("AX tree exceeds probe budget")?;
            for i in 0..count {
                let node: *mut Object = msg_send![children, objectAtIndex: i];
                if node.is_null() {
                    return Err("invalid AX child");
                }
                let id: *mut Object = msg_send![node, accessibilityIdentifier];
                if matches_text(id, |s| s == expected) && found.replace(node).is_some() {
                    return Err("ambiguous AX identifier");
                }
                let nested: *mut Object = msg_send![node, accessibilityChildren];
                if !nested.is_null() {
                    pending.push(nested);
                }
            }
        }
        let Some(button) = found else {
            return Ok(false);
        };
        let role: *mut Object = msg_send![button, accessibilityRole];
        let title: *mut Object = msg_send![button, accessibilityTitle];
        if !matches_text(role, |s| s == expected_role) {
            return Err("incorrect native accessibility role");
        }
        if !matches_text(title, |s| {
            !s.trim().is_empty() && label.is_none_or(|name| s == name)
        }) {
            return Err("native control missing or unexpected accessible name");
        }
        if let Some(percent) = percent {
            if expected_role != "AXSlider" {
                return Err("expected a slider");
            }
            let value: *mut Object = msg_send![button, accessibilityValue];
            let low: *mut Object = msg_send![button, accessibilityMinValue];
            let high: *mut Object = msg_send![button, accessibilityMaxValue];
            let number = |obj: *mut Object| -> Result<f64, &'static str> {
                if obj.is_null() {
                    return Err("missing AX slider value");
                }
                let numeric: BOOL = msg_send![obj, isKindOfClass:class!(NSNumber)];
                if numeric == NO {
                    return Err("missing AX slider number");
                }
                let number: f64 = msg_send![obj, doubleValue];
                if !number.is_finite() {
                    return Err("non-finite AX slider number");
                }
                Ok(number)
            };
            let (value, low, high) = (number(value)?, number(low)?, number(high)?);
            if high <= low
                || ((value - low) * 100. / (high - low) - f64::from(percent)).abs() > 0.0001
            {
                return Err("incorrect AX slider progress");
            }
        }
        if activate {
            let enabled: BOOL = msg_send![button, isAccessibilityEnabled];
            if enabled == NO {
                return Err("AX button disabled");
            }
            let accepted: BOOL = msg_send![button, accessibilityPerformPress];
            if accepted == NO {
                return Err("AX press rejected");
            }
        }
        Ok(true)
    })
}

/// The caller supplies a nullable NSString borrowed from an AccessKit node.
unsafe fn matches_text(value: *mut Object, test: impl FnOnce(&str) -> bool) -> bool {
    if value.is_null() {
        return false;
    }
    // SAFETY: The NSString and its UTF-8 buffer live through this synchronous
    // check. Use its exact length so an embedded NUL cannot match an ID prefix.
    unsafe {
        let len: usize = msg_send![value, lengthOfBytesUsingEncoding: 4usize]; // NSUTF8StringEncoding
        let bytes: *const std::ffi::c_char = msg_send![value, UTF8String];
        !bytes.is_null()
            && len <= isize::MAX as usize
            && std::str::from_utf8(std::slice::from_raw_parts(bytes.cast(), len)).is_ok_and(test)
    }
}
