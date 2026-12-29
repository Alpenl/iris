//! Probe only this GPUI window's native AccessKit controls on the AppKit thread.
#![cfg(all(target_os = "macos", feature = "devtools"))]

use gpui::{App, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput, Window};
use objc::runtime::{BOOL, NO, Object};
use objc::{class, msg_send, sel, sel_impl};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub(crate) fn send_key(name: &str, window: &mut Window, cx: &mut App) -> Result<(), &'static str> {
    let key = key_down(name, window, cx)?;
    key_up(key, window, cx);
    Ok(())
}

pub(crate) fn key_down(
    name: &str,
    window: &mut Window,
    cx: &mut App,
) -> Result<Keystroke, &'static str> {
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
    Ok(key)
}

pub(crate) fn key_up(key: Keystroke, window: &mut Window, cx: &mut App) {
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: key }), cx);
}

/// The first query activates AccessKit. Retry on a later frame while the node is absent.
pub(crate) fn inspect(
    window: &Window,
    expected: &str,
    label: Option<&str>,
) -> Result<bool, &'static str> {
    named(window, expected, "AXButton", label)
}

/// Keep a platform control across frames just as a native client can. This
/// owns the AX object, not the plugin view. It stays on the AppKit thread.
pub(crate) struct Button(objc::rc::StrongPtr);

impl Button {
    pub(crate) fn perform_press(&self) -> bool {
        // SAFETY: button() retained this AXButton. AccessKit resolves the
        // target on each request, even if its view has since been removed.
        let accepted: BOOL = unsafe { msg_send![*self.0, accessibilityPerformPress] };
        accepted != NO
    }
}

pub(crate) fn button(window: &Window, expected: &str) -> Result<Option<Button>, &'static str> {
    let mut saved = None;
    // SAFETY: with_control lends a live AXButton inside its autorelease pool.
    // StrongPtr balances this explicit retain when the probe drops the handle.
    with_control(window, expected, "AXButton", None, |button| unsafe {
        let enabled: BOOL = msg_send![button, isAccessibilityEnabled];
        if enabled == NO {
            return Err("AX button disabled");
        }
        saved = Some(Button(objc::rc::StrongPtr::retain(
            std::ptr::from_ref(button).cast_mut(),
        )));
        Ok(true)
    })?;
    Ok(saved)
}

/// A true result means AX accepted the press. Verify its effect separately and never retry it.
pub(crate) fn press(window: &Window, expected: &str) -> Result<bool, &'static str> {
    match button(window, expected)? {
        None => Ok(false),
        Some(target) if target.perform_press() => Ok(true),
        Some(_) => Err("AX press rejected"),
    }
}

pub(crate) fn input(window: &Window) -> Result<bool, &'static str> {
    named(window, "seek-field", "AXTextField", Some("跳转时间"))
}

pub(crate) fn named(
    window: &Window,
    expected: &str,
    role: &str,
    label: Option<&str>,
) -> Result<bool, &'static str> {
    with_control(window, expected, role, label, |_| Ok(true))
}

pub(super) fn with_control(
    window: &Window,
    expected: &str,
    expected_role: &str,
    label: Option<&str>,
    check: impl FnOnce(&Object) -> Result<bool, &'static str>,
) -> Result<bool, &'static str> {
    inspect_control(window, expected, expected_role, label, false, check)
}

/// The native tree can lag a successfully dispatched AX press by a frame.
/// Poll only the title. Do not repeat the action while waiting for a redraw.
pub(crate) fn button_updated(
    window: &Window,
    expected: &str,
    title: &str,
) -> Result<bool, &'static str> {
    inspect_control(window, expected, "AXButton", Some(title), true, |_| {
        Ok(true)
    })
}

fn inspect_control(
    window: &Window,
    expected: &str,
    expected_role: &str,
    label: Option<&str>,
    waiting_for_title: bool,
    check: impl FnOnce(&Object) -> Result<bool, &'static str>,
) -> Result<bool, &'static str> {
    if expected.trim().is_empty() || !window.is_a11y_enabled() {
        return Err("AX probe needs a control identifier and an accessible window");
    }
    // SAFETY: On the main thread the borrowed GPUI handle keeps its NSView alive.
    // AccessKit subclasses the window's contentView, which owns the GPUI subview.
    // Its accessibilityChildren arrays retain their PlatformNodes. The
    // callback borrows them here and must retain any object it keeps.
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
        let Some(control) = found else {
            return Ok(false);
        };
        let role: *mut Object = msg_send![control, accessibilityRole];
        let title: *mut Object = msg_send![control, accessibilityTitle];
        if !matches_text(role, |s| s == expected_role) {
            return Err("incorrect native accessibility role");
        }
        if !matches_text(title, |s| {
            !s.trim().is_empty() && label.is_none_or(|name| s == name)
        }) {
            if waiting_for_title {
                return Ok(false);
            }
            return Err("native control missing or unexpected accessible name");
        }
        check(&*control)
    })
}

/// The caller supplies a nullable object borrowed from an AccessKit node.
pub(super) unsafe fn matches_text(value: *mut Object, test: impl FnOnce(&str) -> bool) -> bool {
    if value.is_null() {
        return false;
    }
    // SAFETY: The NSString and its UTF-8 buffer live through this synchronous
    // check. Use its exact length so an embedded NUL cannot match an ID prefix.
    unsafe {
        let string: BOOL = msg_send![value, isKindOfClass:class!(NSString)];
        if string == NO {
            return false;
        }
        let len: usize = msg_send![value, lengthOfBytesUsingEncoding: 4usize]; // NSUTF8StringEncoding
        let bytes: *const std::ffi::c_char = msg_send![value, UTF8String];
        !bytes.is_null()
            && len <= isize::MAX as usize
            && std::str::from_utf8(std::slice::from_raw_parts(bytes.cast(), len)).is_ok_and(test)
    }
}
