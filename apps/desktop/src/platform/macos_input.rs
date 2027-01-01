//! Exercise GPUIView's NSTextInputClient bridge with a synthetic time field.
//! This does not switch input sources, open an IME or verify its candidate UI.
#![cfg(all(target_os = "macos", feature = "devtools"))]

use std::sync::mpsc;

use gpui::{App, FocusHandle, Window};
use objc::rc::StrongPtr;
use objc::runtime::{BOOL, NO, Object};
use objc::{class, msg_send, sel, sel_impl};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Mark,
    Commit,
    Replace,
}

/// Schedule one step after the focused field has painted. Before each step
/// the owner must confirm the probe field, edit revision and exact draft
/// (empty, marked "时间", committed "时间"). Await the reply and repaint
/// before advancing. Never retry an error: the bridge may have edited the field.
pub(crate) fn run(
    window: &Window,
    cx: &App,
    focus: &FocusHandle,
    step: Step,
    unchanged: impl FnOnce(&App) -> bool + 'static,
) -> mpsc::Receiver<Result<(), &'static str>> {
    let (tx, rx) = mpsc::sync_channel(1);
    let focus = focus.clone();
    // NSTextInputClient calls back into AsyncWindowContext::update synchronously.
    // Send its messages on the foreground executor outside the App borrow.
    window
        .spawn(cx, async move |cx| {
            let target = cx.update(|window, cx| {
                if !focus.is_focused(window) || !window.is_window_active() || !unchanged(cx) {
                    return Err("probe focus or draft changed");
                }
                let handle =
                    HasWindowHandle::window_handle(window).map_err(|_| "missing window")?;
                let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                    return Err("expected an AppKit window");
                };
                // SAFETY: The borrowed AppKit handle points to a live GPUIView.
                // Keep it alive only until this synchronous foreground step ends.
                unsafe {
                    let main: BOOL = msg_send![class!(NSThread), isMainThread];
                    if main == NO {
                        return Err("input probe requires the main thread");
                    }
                    Ok(StrongPtr::retain(appkit.ns_view.as_ptr().cast()))
                }
            });
            let result = target
                .map_err(|_| "probe window closed")
                .flatten()
                .and_then(|view| apply(view, step));
            let _ = tx.try_send(result);
        })
        .detach();
    rx
}

// AppKit NSRange uses two NSUInteger fields in UTF-16 code units. NSNotFound
// is NSIntegerMax, including for the unmarked range returned by GPUI.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Range(usize, usize);

const NONE: Range = Range(isize::MAX as usize, 0);
const CHINESE: Range = Range(0, 2);
const CARET: Range = Range(2, 0);

// NSRect is a CGPoint followed by a CGSize on 64-bit macOS.
#[repr(C)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Translate this window's native slider frame into GPUI logical coordinates.
/// Never move the system pointer or send events to a different application.
pub(crate) fn slider_point(
    window: &Window,
    id: &str,
    label: &str,
    ratio: f64,
) -> Result<gpui::Point<gpui::Pixels>, &'static str> {
    let handle = HasWindowHandle::window_handle(window).map_err(|_| "missing window")?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return Err("expected an AppKit window");
    };
    let mut at = None;
    // SAFETY: with_control borrows the control on the AppKit thread and this
    // window keeps its view alive. All coordinates use AppKit points.
    super::macos_probe::with_control(window, id, "AXSlider", Some(label), |control| unsafe {
        let view = appkit.ns_view.as_ptr().cast::<Object>();
        let win: *mut Object = msg_send![view, window];
        if win.is_null() {
            return Err("detached slider probe");
        }
        let screen: Rect = msg_send![control, accessibilityFrame];
        let frame: Rect = msg_send![win, convertRectFromScreen: screen];
        let rect: Rect = msg_send![view, convertRect:frame fromView:std::ptr::null_mut::<Object>()];
        let flipped: BOOL = msg_send![view, isFlipped];
        let x = rect.x + ratio * rect.width;
        let y = rect.y + rect.height / 2.;
        let size = window.viewport_size();
        let w = f64::from(f32::from(size.width));
        let h = f64::from(f32::from(size.height));
        let y = if flipped == NO { h - y } else { y };
        if rect.width < 10. || rect.height <= 0. || !(0.0..w).contains(&x) || !(0.0..h).contains(&y)
        {
            return Err("slider outside the measured window");
        }
        at = Some(gpui::point(gpui::px(x as f32), gpui::px(y as f32)));
        Ok(true)
    })?;
    at.ok_or("missing native slider")
}

fn apply(view: StrongPtr, step: Step) -> Result<(), &'static str> {
    // SAFETY: Only the retained GPUIView of this AppKit window receives
    // NSTextInputClient messages. Its selectors use NSRange by value and
    // return NSRect in screen points. NSString arguments live through the pool.
    objc::rc::autoreleasepool(|| unsafe {
        let win: *mut Object = msg_send![*view, window];
        if win.is_null() {
            return Err("detached probe view");
        }
        let key: BOOL = msg_send![win, isKeyWindow];
        let responder: *mut Object = msg_send![win, firstResponder];
        if key == NO || responder != *view {
            return Err("probe view is not the key window's first responder");
        }
        for selector in [
            sel!(selectedRange),
            sel!(markedRange),
            sel!(setMarkedText:selectedRange:replacementRange:),
            sel!(insertText:replacementRange:),
            sel!(firstRectForCharacterRange:actualRange:),
        ] {
            let supported: BOOL = msg_send![*view, respondsToSelector: selector];
            if supported == NO {
                return Err("missing NSTextInputClient selector");
            }
        }
        let frame: Rect = msg_send![win, frame];
        let (before, after) = match step {
            Step::Mark => ((Range(0, 0), NONE), (CARET, CHINESE)),
            Step::Commit => ((CARET, CHINESE), (CARET, NONE)),
            Step::Replace => ((CARET, NONE), (Range(5, 0), NONE)),
        };
        let ranges = || -> (Range, Range) {
            (
                msg_send![*view, selectedRange],
                msg_send![*view, markedRange],
            )
        };
        if ranges() != before {
            return Err("unexpected input selection or composition");
        }
        if step == Step::Commit {
            let caret: Rect = msg_send![*view, firstRectForCharacterRange: CARET
                actualRange: std::ptr::null_mut::<Range>()];
            if !caret.x.is_finite()
                || !caret.y.is_finite()
                || !caret.width.is_finite()
                || !caret.height.is_finite()
                || caret.width < 0.0
                || caret.height <= 0.0
                || !(frame.x..=frame.x + frame.width).contains(&caret.x)
                || !(frame.y..=frame.y + frame.height).contains(&caret.y)
            {
                return Err("missing or invalid input candidate anchor");
            }
        }
        let value = if step == Step::Replace {
            c"00:06"
        } else {
            c"时间"
        };
        let text: *mut Object = msg_send![class!(NSString), stringWithUTF8String: value.as_ptr()];
        if text.is_null() {
            return Err("input probe string unavailable");
        }
        if step == Step::Mark {
            let _: () = msg_send![*view, setMarkedText: text selectedRange: CARET replacementRange: Range(0, 0)];
        } else {
            let _: () = msg_send![*view, insertText: text replacementRange: CHINESE];
        }
        if ranges() != after {
            return Err("input bridge did not apply the requested step");
        }
        Ok(())
    })
}

pub(crate) fn text_is(window: &Window, expected: &str) -> Result<bool, &'static str> {
    // SAFETY: The AXTextField and its NSString value are borrowed for this main-thread call.
    super::macos_probe::with_control(
        window,
        "seek-field",
        "AXTextField",
        Some("跳转时间"),
        |control| unsafe {
            let value: *mut Object = msg_send![control, accessibilityValue];
            Ok(super::macos_probe::matches_text(value, |s| s == expected))
        },
    )
}

pub(crate) enum Slider {
    Set(f64),
    Read { value: f64, maximum: f64 },
}

pub(crate) fn slider(
    window: &Window,
    id: &str,
    label: &str,
    operation: Slider,
) -> Result<bool, &'static str> {
    // SAFETY: The slider and its NSNumber values are used synchronously on the AppKit thread.
    super::macos_probe::with_control(window, id, "AXSlider", Some(label), |control| unsafe {
        if let Slider::Read {
            value: expected,
            maximum,
        } = operation
        {
            let value: *mut Object = msg_send![control, accessibilityValue];
            let low: *mut Object = msg_send![control, accessibilityMinValue];
            let high: *mut Object = msg_send![control, accessibilityMaxValue];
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
            if low != 0. || (high - maximum).abs() > 0.0001 || !(low..=high).contains(&value) {
                return Err("incorrect AX slider range");
            }
            return Ok((value - expected).abs() <= 0.0001);
        }
        if let Slider::Set(target) = operation {
            if !target.is_finite() {
                return Err("expected a numeric slider request");
            }
            let allowed: BOOL =
                msg_send![control, isAccessibilitySelectorAllowed:sel!(setAccessibilityValue:)];
            if allowed == NO {
                return Err("AX slider is not adjustable");
            }
            let number: *mut Object = msg_send![class!(NSNumber), numberWithDouble:target];
            let _: () = msg_send![control, setAccessibilityValue:number];
        }
        Ok(true)
    })
}
