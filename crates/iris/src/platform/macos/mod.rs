//! macOS native window, sleep prevention, media key, and debug synthetic input helpers.

mod drop_target;
mod imageio;
mod pdf;
pub(super) mod photo_transfer;
mod save_dialog;
#[cfg(any(debug_assertions, feature = "devtools"))]
mod snapshot;

use std::ffi::{c_char, c_void};
use std::os::unix::ffi::OsStrExt as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use cocoa::base::{BOOL, NO, YES, id, nil};
use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use iris_core::photo::transfer::LocalPhoto;
use objc::declare::ClassDecl;
use objc::runtime::{Class, Object, Sel};
use objc::{class, msg_send, sel, sel_impl};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::{
    MediaKey, NativeLightSlot, NowPlaying, SafeModePromptChoice, macos_alert_response_to_choice,
};

/// AppKit's hide-until-movement reveals the pointer even for sub-threshold jitter.
/// Iris owns the fullscreen wake threshold, so pair each hide with one explicit unhide.
pub(crate) fn set_cursor_hidden(hidden: bool) {
    // SAFETY: IrisWindow balances these calls on the AppKit main thread, including on drop.
    unsafe {
        if hidden {
            let _: () = msg_send![class!(NSCursor), hide];
        } else {
            let _: () = msg_send![class!(NSCursor), unhide];
        }
    }
}

pub(crate) fn open_web_window(url: &url::Url) {
    unsafe extern "C" {
        fn iris_web_open(address: *const c_char);
    }
    if let Ok(address) = std::ffi::CString::new(url.as_str()) {
        // SAFETY: Called on the UI thread. WebKit's wrapper copies the URL before returning.
        unsafe { iris_web_open(address.as_ptr()) };
    }
}

pub(crate) use drop_target::install_external_drop_target;
pub(crate) use imageio::{PhotoPixels, decode_photo, decode_photo_bytes, photo_from_bgra};
pub(super) use imageio::{decode_thumbnail_imageio, decode_thumbnail_imageio_bytes};
pub(super) use pdf::render_pdf_page;
pub(crate) use save_dialog::prompt_for_save_path;
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) use snapshot::{snapshot_backend, snapshot_window};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
}

/// `kCGEventSourceStateHIDSystemState` (1) and `kCGEventFlagMaskShift` (`1 << 17`).
const CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;
const CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
/// `NSAlertStyleWarning` (0).
const NS_ALERT_STYLE_WARNING: usize = 0;

/// Returns the shared `NSApplication` instance, preferring GPUI's `GPUIApplication`
/// subclass when registered so pre-launch modal alerts never freeze `NSApp` as a plain
/// `NSApplication` lacking GPUI's `platform` ivar.
unsafe fn shared_application() -> id {
    let app_cls = Class::get("GPUIApplication").unwrap_or_else(|| class!(NSApplication));
    // SAFETY: `app_cls` is `GPUIApplication` (subclass of `NSApplication`) or `NSApplication`.
    unsafe { msg_send![app_cls, sharedApplication] }
}

pub(super) fn show_profile_error(message: &str) {
    // SAFETY: AppKit runs on the main thread. The alert owns its strings
    // through the synchronous modal loop, before GPUI has created a window.
    objc::rc::autoreleasepool(|| unsafe {
        let main: BOOL = msg_send![class!(NSThread), isMainThread];
        if main == NO {
            return;
        }
        let app = shared_application();
        let screen: id = msg_send![class!(NSScreen), mainScreen];
        if app == nil || screen == nil {
            return;
        }
        let alert: id = msg_send![class!(NSAlert), new];
        let title = NSString::alloc(nil).init_str("Iris");
        let detail = NSString::alloc(nil).init_str(message);
        let _: () = msg_send![alert, setMessageText: title];
        let _: () = msg_send![alert, setInformativeText: detail];
        let _: () = msg_send![app, activateIgnoringOtherApps: YES];
        let _: isize = msg_send![alert, runModal];
        let _: () = msg_send![detail, release];
        let _: () = msg_send![title, release];
        let _: () = msg_send![alert, release];
    });
}

pub(super) fn is_safe_mode_shift_held() -> bool {
    // SAFETY: `CGEventSourceFlagsState` is a pure CoreGraphics HID modifier state query
    // safe to invoke before `Application::run` initializes the AppKit event loop.
    let flags = unsafe { CGEventSourceFlagsState(CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE) };
    (flags & CG_EVENT_FLAG_MASK_SHIFT) != 0
}

pub(super) fn prompt_safe_mode_choice(
    title: &str,
    detail: &str,
    safe_mode_label: &str,
    normal_retry_label: &str,
    quit_label: &str,
) -> SafeModePromptChoice {
    // SAFETY: AppKit modal alerts run synchronously on the main thread. Every owned
    // Objective-C object created via `new`/`alloc` is explicitly released after `runModal`.
    objc::rc::autoreleasepool(|| unsafe {
        let main: BOOL = msg_send![class!(NSThread), isMainThread];
        if main == NO {
            return SafeModePromptChoice::SafeMode;
        }
        let app = shared_application();
        let screen: id = msg_send![class!(NSScreen), mainScreen];
        if app == nil || screen == nil {
            return SafeModePromptChoice::SafeMode;
        }
        let alert: id = msg_send![class!(NSAlert), new];
        let title_ns = NSString::alloc(nil).init_str(title);
        let detail_ns = NSString::alloc(nil).init_str(detail);
        let safe_btn_ns = NSString::alloc(nil).init_str(safe_mode_label);
        let normal_btn_ns = NSString::alloc(nil).init_str(normal_retry_label);
        let quit_btn_ns = NSString::alloc(nil).init_str(quit_label);
        let esc_ns = NSString::alloc(nil).init_str("\x1b");

        let _: () = msg_send![alert, setAlertStyle: NS_ALERT_STYLE_WARNING];
        let _: () = msg_send![alert, setMessageText: title_ns];
        let _: () = msg_send![alert, setInformativeText: detail_ns];
        // First button is the default Return action (1000), second is NormalRetry (1001),
        // third is Quit (1002) and explicitly bound to Escape for both locales.
        let _: id = msg_send![alert, addButtonWithTitle: safe_btn_ns];
        let _: id = msg_send![alert, addButtonWithTitle: normal_btn_ns];
        let quit_btn: id = msg_send![alert, addButtonWithTitle: quit_btn_ns];
        if quit_btn != nil {
            let _: () = msg_send![quit_btn, setKeyEquivalent: esc_ns];
        }

        let _: () = msg_send![app, activateIgnoringOtherApps: YES];
        let response: isize = msg_send![alert, runModal];

        let _: () = msg_send![esc_ns, release];
        let _: () = msg_send![quit_btn_ns, release];
        let _: () = msg_send![normal_btn_ns, release];
        let _: () = msg_send![safe_btn_ns, release];
        let _: () = msg_send![detail_ns, release];
        let _: () = msg_send![title_ns, release];
        let _: () = msg_send![alert, release];

        macos_alert_response_to_choice(response)
    })
}

pub(super) fn show_safe_mode_instance_conflict(title: &str, detail: &str, ok_label: &str) {
    // SAFETY: AppKit modal alerts run synchronously on the main thread. Every owned
    // Objective-C object created via `new`/`alloc` is explicitly released after `runModal`.
    objc::rc::autoreleasepool(|| unsafe {
        let main: BOOL = msg_send![class!(NSThread), isMainThread];
        if main == NO {
            return;
        }
        let app = shared_application();
        let screen: id = msg_send![class!(NSScreen), mainScreen];
        if app == nil || screen == nil {
            return;
        }
        let alert: id = msg_send![class!(NSAlert), new];
        let title_ns = NSString::alloc(nil).init_str(title);
        let detail_ns = NSString::alloc(nil).init_str(detail);
        let ok_btn_ns = NSString::alloc(nil).init_str(ok_label);

        let _: () = msg_send![alert, setAlertStyle: NS_ALERT_STYLE_WARNING];
        let _: () = msg_send![alert, setMessageText: title_ns];
        let _: () = msg_send![alert, setInformativeText: detail_ns];
        let _: id = msg_send![alert, addButtonWithTitle: ok_btn_ns];

        let _: () = msg_send![app, activateIgnoringOtherApps: YES];
        let _: isize = msg_send![alert, runModal];

        let _: () = msg_send![ok_btn_ns, release];
        let _: () = msg_send![detail_ns, release];
        let _: () = msg_send![title_ns, release];
        let _: () = msg_send![alert, release];
    });
}

pub(super) fn system_locale_tag() -> Option<String> {
    // SAFETY: Creates and drains a local `NSAutoreleasePool` around `NSLocale` queries.
    unsafe {
        let pool: id = msg_send![class!(NSAutoreleasePool), new];
        let tag = read_preferred_language();
        if pool != nil {
            let _: () = msg_send![pool, drain];
        }
        tag
    }
}

pub(super) unsafe fn nsstring_to_string(ns: id) -> Option<String> {
    if ns == nil {
        return None;
    }
    // SAFETY: Caller passes a valid `NSString` pointer; `UTF8String` returns a NUL-terminated
    // interior buffer valid for the enclosing autorelease pool.
    let utf8: *const c_char = unsafe { msg_send![ns, UTF8String] };
    if utf8.is_null() {
        return None;
    }
    Some(
        // SAFETY: `utf8` was checked non-null and is NUL-terminated by `NSString::UTF8String`.
        unsafe { std::ffi::CStr::from_ptr(utf8) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn read_preferred_language() -> Option<String> {
    // SAFETY: Invoked inside an active autorelease pool; `preferredLanguages` returns an
    // `NSArray<NSString *>` and index `0` is bounds-checked via `count`.
    unsafe {
        let langs: id = msg_send![class!(NSLocale), preferredLanguages];
        if langs == nil {
            return None;
        }
        let count: usize = msg_send![langs, count];
        if count == 0 {
            return None;
        }
        let first: id = msg_send![langs, objectAtIndex: 0usize];
        let value = nsstring_to_string(first)?.trim().to_owned();
        (!value.is_empty()).then_some(value)
    }
}

pub(super) fn ns_view(window: &gpui::Window) -> Option<id> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else {
        return None;
    };
    Some(h.ns_view.as_ptr() as id)
}

fn ns_window(window: &gpui::Window) -> Option<id> {
    let view = ns_view(window)?;
    // SAFETY: `view` is a live `NSView` owned by the borrowed GPUI window on the main thread.
    let win: id = unsafe { msg_send![view, window] };
    (win != nil).then_some(win)
}

/// Query only this test window. Its backing store may contain a valid image
/// while the window is minimized or fully covered.
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn window_visibility(window: &gpui::Window) -> &'static str {
    let Some(win) = ns_window(window) else {
        return "missing";
    };
    // SAFETY: Called from the GPUI window callback on AppKit's main thread.
    unsafe {
        let minimized: BOOL = msg_send![win, isMiniaturized];
        let occlusion: usize = msg_send![win, occlusionState];
        if minimized == YES {
            "minimized"
        } else if occlusion & (1 << 1) != 0 {
            // NSWindowOcclusionStateVisible
            "visible"
        } else {
            "occluded"
        }
    }
}

fn native_light_diameter(w: f64, h: f64) -> f64 {
    (w.min(h) - (h - w).max(0.0)).max(8.0)
}

pub(crate) fn next_traffic_light_slot(window: &gpui::Window) -> Option<NativeLightSlot> {
    let win = ns_window(window)?;
    // SAFETY: `win` is a live main-thread `NSWindow`; all returned button pointers are null-checked.
    unsafe {
        let close_btn: id = msg_send![win, standardWindowButton: 0u64];
        let min_btn: id = msg_send![win, standardWindowButton: 1u64];
        let zoom_btn: id = msg_send![win, standardWindowButton: 2u64];
        if close_btn == nil || min_btn == nil || zoom_btn == nil {
            return None;
        }
        let close: NSRect = msg_send![close_btn, frame];
        let min: NSRect = msg_send![min_btn, frame];
        let zoom: NSRect = msg_send![zoom_btn, frame];
        let zb: NSRect = msg_send![zoom_btn, bounds];
        let zoom_w: NSRect = msg_send![zoom_btn, convertRect: zb toView: nil];
        let win_frame: NSRect = msg_send![win, frame];
        if [close, min, zoom, zoom_w, win_frame].iter().any(|f| {
            ![f.origin.x, f.origin.y, f.size.width, f.size.height]
                .iter()
                .all(|v| v.is_finite())
        }) {
            return None;
        }
        let spacing = (min.origin.x - close.origin.x).max(16.0);
        let center_x = (zoom_w.origin.x + spacing + zoom_w.size.width / 2.0) as f32;
        let center_y =
            (win_frame.size.height - (zoom_w.origin.y + zoom_w.size.height / 2.0)) as f32;
        let diameter = native_light_diameter(zoom.size.width, zoom.size.height) as f32;
        (center_x.is_finite() && center_y.is_finite() && diameter.is_finite()).then_some(
            NativeLightSlot {
                center_x,
                center_y,
                diameter,
                spacing: spacing as f32,
                // Only the older plain buttons have frames taller than wide.
                flat: zoom.size.height > zoom.size.width,
            },
        )
    }
}

/// AppKit keys rollover by the identity of its own NSTrackingArea. A second
/// area with the same owner doesn't light up the buttons. Only deliver the
/// enter/exit to that view, synchronously, without posting a system event.
fn pin_rollover_event_class() -> Option<&'static Class> {
    extern "C" fn area(event: &Object, _: Sel) -> id {
        // SAFETY: `irisArea` ivar is registered as `id` on `IrisLightRolloverEvent`.
        unsafe { *event.get_ivar("irisArea") }
    }
    extern "C" fn kind(event: &Object, _: Sel) -> u64 {
        // SAFETY: `irisKind` ivar is registered as `u64` on `IrisLightRolloverEvent`.
        unsafe { *event.get_ivar("irisKind") }
    }
    static CLASS: std::sync::OnceLock<Option<&Class>> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut decl = ClassDecl::new("IrisLightRolloverEvent", class!(NSEvent))?;
        decl.add_ivar::<id>("irisArea");
        decl.add_ivar::<u64>("irisKind");
        // SAFETY: Both `extern "C"` function signatures match the `NSEvent` selectors they override.
        unsafe {
            decl.add_method(
                sel!(trackingArea),
                area as extern "C" fn(&Object, Sel) -> id,
            );
            decl.add_method(sel!(type), kind as extern "C" fn(&Object, Sel) -> u64);
        }
        Some(decl.register())
    })
}

fn is_lights_area(rect: NSRect, close: NSRect, zoom: NSRect) -> bool {
    // Only match the group, never the green button's separate zoom menu.
    (rect.origin.x - close.origin.x).abs() <= 0.5
        && (rect.origin.y - close.origin.y).abs() <= 0.5
        && (rect.size.height - close.size.height).abs() <= 0.5
        && (rect.size.width - (zoom.origin.x + zoom.size.width - close.origin.x)).abs() <= 0.5
}

pub(crate) fn sync_pin_hover(window: &gpui::Window, inside: bool) {
    if window.is_fullscreen() {
        return;
    }
    let Some(win) = ns_window(window) else { return };
    // SAFETY: Runs on AppKit's main thread; every returned Cocoa object is null-checked and
    // `event`/`area` are retained across the synchronous `mouseEntered:`/`mouseExited:` dispatch.
    unsafe {
        let close: id = msg_send![win, standardWindowButton: 0u64];
        let zoom: id = msg_send![win, standardWindowButton: 2u64];
        if close == nil || zoom == nil {
            return;
        }
        let bar: id = msg_send![close, superview];
        let zoom_bar: id = msg_send![zoom, superview];
        if bar == nil || zoom_bar != bar {
            return;
        }
        let first: NSRect = msg_send![close, frame];
        let last: NSRect = msg_send![zoom, frame];
        // AppKit can retain the pre-resize tracking rect after GPUI moves
        // the buttons. Refresh on entry instead of guessing at stale bounds.
        if inside {
            let _: () = msg_send![bar, updateTrackingAreas];
        }
        let areas: id = msg_send![bar, trackingAreas];
        let count: usize = msg_send![areas, count];
        for i in 0..count {
            let area: id = msg_send![areas, objectAtIndex: i];
            let owner: id = msg_send![area, owner];
            let options: usize = msg_send![area, options];
            let rect: NSRect = msg_send![area, rect];
            if owner != bar || options & 1 == 0 || !is_lights_area(rect, first, last) {
                continue;
            }
            let Some(cls) = pin_rollover_event_class() else {
                return;
            };
            let event: id = msg_send![cls, new];
            if event == nil {
                return;
            }
            let _guard = objc::rc::StrongPtr::new(event);
            let _area_guard = objc::rc::StrongPtr::retain(area);
            (*event).set_ivar("irisArea", area);
            (*event).set_ivar("irisKind", if inside { 8u64 } else { 9u64 });
            if inside {
                let _: () = msg_send![bar, mouseEntered: event];
            } else {
                let _: () = msg_send![bar, mouseExited: event];
            }
            (*event).set_ivar("irisArea", nil);
            break;
        }
    }
}

/// Shows or hides native macOS traffic-light buttons and vertically centers them
/// within `titlebar_h` when windowed via GPUI 0.3.0's native titlebar APIs.
pub(crate) fn sync_traffic_lights(window: &gpui::Window, visible: bool, titlebar_h: f32) {
    let fullscreen = window.is_fullscreen();
    window.set_native_titlebar_visibility(visible || fullscreen);
    if !fullscreen && visible && titlebar_h.is_finite() {
        let top_inset = ((titlebar_h - 16.0) * 0.5).max(4.0);
        window.set_traffic_light_position(gpui::point(gpui::px(12.0), gpui::px(top_inset)));
    }
}

/// GPUI 0.3.0 reports key-window status for is_window_hovered on macOS. A fullscreen
/// window can stay key while the pointer is on another display.
pub(crate) fn is_cursor_inside_window(window: &gpui::Window) -> bool {
    let Some(win) = ns_window(window) else {
        return false;
    };
    // SAFETY: read AppKit screen coordinates on the window's owning thread.
    unsafe {
        let frame: NSRect = msg_send![win, frame];
        let mouse: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        mouse.x >= frame.origin.x
            && mouse.x < frame.origin.x + frame.size.width
            && mouse.y >= frame.origin.y
            && mouse.y < frame.origin.y + frame.size.height
    }
}

fn should_strip_menu_key_equivalent(key_equiv: &str, modifier_mask: usize) -> bool {
    if key_equiv.is_empty() {
        return false;
    }
    modifier_mask == 0
        || key_equiv.eq_ignore_ascii_case("tab")
        || key_equiv.eq_ignore_ascii_case("enter")
        || key_equiv.chars().count() > 1
}

unsafe fn sanitize_menu_key_equivalents(menu: id, empty: id, services_menu: id) {
    if menu == nil || menu == services_menu {
        return;
    }
    // SAFETY: Caller passes a valid main-thread `NSMenu` inside an autorelease pool.
    let count: isize = unsafe { msg_send![menu, numberOfItems] };
    for i in 0..count {
        // SAFETY: `i` is in `0..count` for the live `NSMenu`.
        let item: id = unsafe { msg_send![menu, itemAtIndex: i] };
        if item == nil {
            continue;
        }
        // SAFETY: `item` is a non-nil `NSMenuItem` owned by `menu`.
        let is_sep: BOOL = unsafe { msg_send![item, isSeparatorItem] };
        if is_sep == YES {
            continue;
        }
        // SAFETY: `item` is a valid `NSMenuItem`.
        let submenu: id = unsafe { msg_send![item, submenu] };
        if submenu != nil {
            // SAFETY: `submenu` is a non-nil child `NSMenu` on the same AppKit main thread.
            unsafe { sanitize_menu_key_equivalents(submenu, empty, services_menu) };
            continue;
        }
        // SAFETY: `item` is a valid `NSMenuItem`; `keyEquivalent` returns a valid `NSString` or nil.
        let key_equiv: id = unsafe { msg_send![item, keyEquivalent] };
        // SAFETY: `item` is a valid `NSMenuItem`.
        let mask: usize = unsafe { msg_send![item, keyEquivalentModifierMask] };
        // SAFETY: `key_equiv` is an `NSString` (or nil) alive for this autorelease pool.
        if let Some(text) = unsafe { nsstring_to_string(key_equiv) }
            && should_strip_menu_key_equivalent(&text, mask)
            && empty != nil
        {
            // SAFETY: `item` is a valid `NSMenuItem` and `empty` is a retained non-nil `NSString`.
            let _: () = unsafe { msg_send![item, setKeyEquivalent: empty] };
            // SAFETY: `item` is a valid `NSMenuItem`.
            let _: () = unsafe { msg_send![item, setKeyEquivalentModifierMask: 0usize] };
        }
    }
}

static APP_MENUS_SYNC_NEEDED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Marks `[NSApp mainMenu]` dirty after `cx.set_menus(...)` so the next `sync_app_menus`
/// call re-polishes the freshly built AppKit menu hierarchy.
pub(crate) fn mark_app_menus_dirty() {
    APP_MENUS_SYNC_NEEDED.store(true, std::sync::atomic::Ordering::Release);
}

/// Polishes `[NSApp mainMenu]` after GPUI `set_menus` for gaps still present in
/// `gpui_platform_macos` 0.3.0 (which now handles `setAllowsAutomaticKeyEquivalentLocalization`,
/// `checked`, `disabled`, and English `"Window"` natively):
/// - registers the localized `"窗口"` menu with AppKit (`setWindowsMenu:`),
/// - strips unmodified (`modifierMask == 0`) and literal multi-char (`"tab"`/`"enter"`)
///   `keyEquivalent`s that `create_menu_item` still attaches, and
/// - keeps `⌘Q` on Quit when a keymap scheme binds unmodified `q` before `cmd-q`.
pub(crate) fn sync_app_menus() {
    if !APP_MENUS_SYNC_NEEDED.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    const NS_COMMAND_KEY_MASK: usize = 1 << 20;

    // SAFETY: Runs on AppKit's main thread inside an autorelease pool; all `NSString`
    // allocations (`empty`, `q`) are explicitly released and menu pointers are null-checked.
    objc::rc::autoreleasepool(|| unsafe {
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        if app == nil {
            return;
        }
        let main_menu: id = msg_send![app, mainMenu];
        if main_menu == nil {
            return;
        }
        // `mark_app_menus_dirty` is the single repaint fence. The main menu is
        // replaced by `cx.set_menus`, so an associated "already polished" bit
        // would survive the replacement and skip sanitizing every later menu.
        APP_MENUS_SYNC_NEEDED.store(false, std::sync::atomic::Ordering::Release);

        let services_menu: id = msg_send![app, servicesMenu];
        let empty = NSString::alloc(nil).init_str("");
        let count: isize = msg_send![main_menu, numberOfItems];
        for i in 0..count {
            let top_item: id = msg_send![main_menu, itemAtIndex: i];
            if top_item == nil {
                continue;
            }
            let submenu: id = msg_send![top_item, submenu];
            if submenu == nil {
                continue;
            }
            let title_id: id = msg_send![submenu, title];
            if let Some(title) = nsstring_to_string(title_id)
                && title == "窗口"
            {
                let _: () = msg_send![app, setWindowsMenu: submenu];
            }
            sanitize_menu_key_equivalents(submenu, empty, services_menu);

            if i == 0 {
                let item_count: isize = msg_send![submenu, numberOfItems];
                if item_count > 0 {
                    let quit_item: id = msg_send![submenu, itemAtIndex: item_count - 1];
                    if quit_item != nil {
                        let ke: id = msg_send![quit_item, keyEquivalent];
                        if nsstring_to_string(ke).is_none_or(|s| s.is_empty()) {
                            let q = NSString::alloc(nil).init_str("q");
                            if q != nil {
                                let _: () = msg_send![quit_item, setKeyEquivalent: q];
                                let _: () = msg_send![
                                    quit_item,
                                    setKeyEquivalentModifierMask: NS_COMMAND_KEY_MASK
                                ];
                                let _: () = msg_send![q, release];
                            }
                        }
                    }
                }
            }
        }
        if empty != nil {
            let _: () = msg_send![empty, release];
        }
    });
}

pub(crate) fn sync_window_icon(_window: &gpui::Window) {}

/// Clears Iris's macOS native Recent Documents list (`NSDocumentController.clearRecentDocuments:`).
pub(super) fn clear_os_recent_documents() {
    // SAFETY: Guards on `NSThread.isMainThread` and null-checks the shared document controller.
    objc::rc::autoreleasepool(|| unsafe {
        let is_main: BOOL = msg_send![class!(NSThread), isMainThread];
        if is_main == NO {
            return;
        }
        let controller: id = msg_send![class!(NSDocumentController), sharedDocumentController];
        if controller != nil {
            let _: () = msg_send![controller, clearRecentDocuments: nil];
        }
    });
}

/// Syncs `NSApplication.appearance` to the active Iris theme polarity via GPUI 0.3.0's
/// native `App::set_window_appearance`.
pub(crate) fn sync_window_appearance(_window: &gpui::Window, dark: bool, cx: &gpui::App) {
    let appearance = if dark {
        gpui::WindowAppearance::Dark
    } else {
        gpui::WindowAppearance::Light
    };
    cx.set_window_appearance(Some(appearance));
}

pub(crate) fn sync_window_appearance_with_border(
    window: &gpui::Window,
    dark: bool,
    _border_color: u32,
    cx: &gpui::App,
) -> bool {
    sync_window_appearance(window, dark, cx);
    true
}

unsafe extern "C" {
    fn objc_getAssociatedObject(object: id, key: *const c_void) -> id;
    fn objc_setAssociatedObject(object: id, key: *const c_void, value: id, policy: usize);
}

fn floating_collection_behavior(original: usize) -> usize {
    const JOIN_ALL_SPACES: usize = 1 << 0;
    const MOVE_TO_ACTIVE_SPACE: usize = 1 << 1;
    const FULL_SCREEN_PRIMARY: usize = 1 << 7;
    const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
    const FULL_SCREEN_NONE: usize = 1 << 9;
    (original & !(MOVE_TO_ACTIVE_SPACE | FULL_SCREEN_PRIMARY | FULL_SCREEN_NONE))
        | JOIN_ALL_SPACES
        | FULL_SCREEN_AUXILIARY
}

/// Keep the original level and collection behavior on the NSWindow itself so
/// repeated preset applications cannot overwrite them or outlive the window.
pub(crate) fn set_always_on_top(window: &gpui::Window, on: bool) {
    static RESTORE_KEY: u8 = 0;
    const RETAIN_NONATOMIC: usize = 1;
    const FLOATING_LEVEL: isize = 3;
    let Some(win) = ns_window(window) else { return };
    let key = (&raw const RESTORE_KEY).cast();
    // SAFETY: `win` is a live main-thread `NSWindow` and `key` has a unique static address;
    // associated `NSArray` of two `NSNumber`s is retained by ObjC runtime and cleared on restore.
    unsafe {
        let saved = objc_getAssociatedObject(win, key);
        if on && saved == nil {
            let level: isize = msg_send![win, level];
            let behavior: usize = msg_send![win, collectionBehavior];
            let values: [id; 2] = [
                msg_send![class!(NSNumber), numberWithInteger: level],
                msg_send![class!(NSNumber), numberWithUnsignedInteger: behavior],
            ];
            let snapshot: id =
                msg_send![class!(NSArray), arrayWithObjects: values.as_ptr() count: values.len()];
            objc_setAssociatedObject(win, key, snapshot, RETAIN_NONATOMIC);
            let _: () =
                msg_send![win, setCollectionBehavior: floating_collection_behavior(behavior)];
            let _: () = msg_send![win, setLevel: level.max(FLOATING_LEVEL)];
        } else if !on && saved != nil {
            let saved_level: id = msg_send![saved, objectAtIndex: 0usize];
            let saved_behavior: id = msg_send![saved, objectAtIndex: 1usize];
            let level: isize = msg_send![saved_level, integerValue];
            let behavior: usize = msg_send![saved_behavior, unsignedIntegerValue];
            let _: () = msg_send![win, setLevel: level];
            let _: () = msg_send![win, setCollectionBehavior: behavior];
            objc_setAssociatedObject(win, key, nil, RETAIN_NONATOMIC);
        }
    }
}

// ---- idle display sleep prevention (IOKit) ----

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: *const c_void,
        assertion_level: u32,
        assertion_name: *const c_void,
        assertion_id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(assertion_id: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub(super) fn CFStringCreateWithCString(
        alloc: *const c_void,
        s: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    pub(super) fn CFURLCreateFromFileSystemRepresentation(
        alloc: *const c_void,
        buf: *const u8,
        len: isize,
        is_dir: bool,
    ) -> *const c_void;
    pub(super) fn CFNumberCreate(
        alloc: *const c_void,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> *const c_void;
    pub(super) fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_cb: *const c_void,
        val_cb: *const c_void,
    ) -> *const c_void;
    pub(super) fn CFRelease(cf: *const c_void);
    pub(super) static kCFBooleanTrue: *const c_void;
    pub(super) static kCFTypeDictionaryKeyCallBacks: c_void;
    pub(super) static kCFTypeDictionaryValueCallBacks: c_void;
}

#[derive(Default)]
pub(crate) struct SleepPreventer {
    assertion_id: Option<u32>,
}

impl SleepPreventer {
    pub(crate) fn new() -> Self {
        Self { assertion_id: None }
    }

    pub(crate) fn set_active(&mut self, active: bool) {
        if active && self.assertion_id.is_none() {
            // SAFETY: Both C strings are static UTF-8 literals; non-null CFStrings are released
            // before returning and `id_out` is valid stack storage.
            unsafe {
                let cf_ty = CFStringCreateWithCString(
                    ptr::null(),
                    c"NoDisplaySleepAssertion".as_ptr(),
                    0x0800_0100,
                );
                let cf_reason = CFStringCreateWithCString(
                    ptr::null(),
                    c"Iris video playback".as_ptr(),
                    0x0800_0100,
                );
                if !cf_ty.is_null() && !cf_reason.is_null() {
                    let mut id_out: u32 = 0;
                    // kIOPMAssertionLevelOn = 255.
                    if IOPMAssertionCreateWithName(cf_ty, 255, cf_reason, &mut id_out) == 0 {
                        self.assertion_id = Some(id_out);
                    }
                }
                if !cf_reason.is_null() {
                    CFRelease(cf_reason);
                }
                if !cf_ty.is_null() {
                    CFRelease(cf_ty);
                }
            }
        } else if !active && let Some(id_val) = self.assertion_id.take() {
            // SAFETY: `id_val` was created by `IOPMAssertionCreateWithName` and taken once.
            unsafe {
                let _ = IOPMAssertionRelease(id_val);
            }
        }
    }
}

impl Drop for SleepPreventer {
    fn drop(&mut self) {
        self.set_active(false);
    }
}

// ---- macOS system media keys & Now Playing (MediaPlayer.framework) ----

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
}

struct MediaTargetState {
    tx: UnboundedSender<MediaKey>,
    enabled: AtomicBool,
}

fn send_media_key(this: &Object, key: MediaKey) -> isize {
    const COMMAND_FAILED: isize = 200;
    // SAFETY: `irisMedia` holds either null or a boxed `MediaTargetState` owned by `this`
    // until `media_target_dealloc`; panics are caught before crossing the ObjC FFI boundary.
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let p: *mut c_void = *this.get_ivar("irisMedia");
        let Some(state) = p.cast::<MediaTargetState>().as_ref() else {
            return COMMAND_FAILED;
        };
        if state.enabled.load(Ordering::Acquire) && state.tx.unbounded_send(key).is_ok() {
            0 // MPRemoteCommandHandlerStatusSuccess
        } else {
            COMMAND_FAILED
        }
    }))
    .unwrap_or_else(|payload| {
        std::mem::forget(payload);
        COMMAND_FAILED
    })
}

extern "C" fn cmd_play(this: &Object, _: Sel, _: id) -> isize {
    send_media_key(this, MediaKey::Play)
}
extern "C" fn cmd_pause(this: &Object, _: Sel, _: id) -> isize {
    send_media_key(this, MediaKey::Pause)
}
extern "C" fn cmd_toggle(this: &Object, _: Sel, _: id) -> isize {
    send_media_key(this, MediaKey::Toggle)
}
extern "C" fn cmd_next(this: &Object, _: Sel, _: id) -> isize {
    send_media_key(this, MediaKey::Next)
}
extern "C" fn cmd_prev(this: &Object, _: Sel, _: id) -> isize {
    send_media_key(this, MediaKey::Prev)
}

extern "C" fn media_target_dealloc(this: &Object, _: Sel) {
    // SAFETY: `dealloc` runs exactly once when no references remain; reclaims the `Box<MediaTargetState>`
    // stored in `irisMedia` during `attach_app`.
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| unsafe {
        let state: *mut c_void = *this.get_ivar("irisMedia");
        if !state.is_null() {
            drop(Box::from_raw(state.cast::<MediaTargetState>()));
        }
    })) {
        std::mem::forget(payload);
    }
    // SAFETY: Chains to `-[NSObject dealloc]` as required by Objective-C subclass teardown.
    unsafe {
        let _: () = msg_send![super(this, class!(NSObject)), dealloc];
    }
}

fn media_commands() -> [(Sel, Sel); 5] {
    [
        (sel!(playCommand), sel!(onPlay:)),
        (sel!(pauseCommand), sel!(onPause:)),
        (sel!(togglePlayPauseCommand), sel!(onToggle:)),
        (sel!(nextTrackCommand), sel!(onNext:)),
        (sel!(previousTrackCommand), sel!(onPrev:)),
    ]
}

fn media_target_class() -> &'static Class {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        let mut decl = ClassDecl::new("IrisMediaKeyTarget", class!(NSObject))
            .expect("IrisMediaKeyTarget class");
        decl.add_ivar::<*mut c_void>("irisMedia");
        // SAFETY: Each `extern "C"` handler signature matches its Objective-C selector encoding.
        unsafe {
            decl.add_method(
                sel!(dealloc),
                media_target_dealloc as extern "C" fn(&Object, Sel),
            );
            for (s, f) in [
                (
                    sel!(onPlay:),
                    cmd_play as extern "C" fn(&Object, Sel, id) -> isize,
                ),
                (sel!(onPause:), cmd_pause),
                (sel!(onToggle:), cmd_toggle),
                (sel!(onNext:), cmd_next),
                (sel!(onPrev:), cmd_prev),
            ] {
                decl.add_method(s, f);
            }
        }
        decl.register();
    });
    Class::get("IrisMediaKeyTarget").expect("IrisMediaKeyTarget")
}

pub(crate) struct MediaKeyBridge {
    target: id,
    state: *mut MediaTargetState,
    command_center: id,
}

impl MediaKeyBridge {
    /// Attaches a single process-wide macOS `MPRemoteCommandCenter` / `MPNowPlayingInfoCenter`
    /// bridge managed by `WindowManager` across all open windows.
    pub(crate) fn attach_app() -> Option<(Self, UnboundedReceiver<MediaKey>)> {
        // SAFETY: Runs on the main thread; loads MediaPlayer.framework with a static C path,
        // registers `target` owning `state` (freed in `media_target_dealloc`), and retains it.
        unsafe {
            if dlopen(
                c"/System/Library/Frameworks/MediaPlayer.framework/MediaPlayer".as_ptr(),
                1,
            )
            .is_null()
            {
                return None;
            }
            let center_cls = Class::get("MPRemoteCommandCenter")?;
            let center: id = msg_send![center_cls, sharedCommandCenter];
            if center == nil {
                return None;
            }
            let (tx, rx) = unbounded();
            let state = Box::into_raw(Box::new(MediaTargetState {
                tx,
                enabled: AtomicBool::new(false),
            }));
            let target: id = msg_send![media_target_class(), new];
            (*target).set_ivar("irisMedia", state as *mut c_void);

            for (cmd_sel, action) in media_commands() {
                let cmd: id = msg_send![center, performSelector: cmd_sel];
                if cmd != nil {
                    let _: () = msg_send![cmd, setEnabled: NO];
                    let _: () = msg_send![cmd, addTarget: target action: action];
                }
            }

            Some((
                Self {
                    target,
                    state,
                    command_center: center,
                },
                rx,
            ))
        }
    }

    /// macOS `MPRemoteCommandCenter` / `MPNowPlayingInfoCenter` are process-wide singletons
    /// attached via [`Self::attach_app`] in `WindowManager`, not per window.
    pub(crate) fn attach(_window: &gpui::Window) -> Option<(Self, UnboundedReceiver<MediaKey>)> {
        None
    }

    fn set_commands_enabled(&self, enabled: bool) {
        // SAFETY: `self.target` owns `self.state` and this bridge retains `self.target` until Drop.
        if unsafe { (*self.state).enabled.swap(enabled, Ordering::AcqRel) } == enabled {
            return;
        }
        let enabled = if enabled { YES } else { NO };
        // SAFETY: `self.command_center` is the process-wide `MPRemoteCommandCenter` singleton.
        unsafe {
            for (selector, _) in media_commands() {
                let cmd: id = msg_send![self.command_center, performSelector: selector];
                if cmd != nil {
                    let _: () = msg_send![cmd, setEnabled: enabled];
                }
            }
        }
    }

    pub(crate) fn update_now_playing(&mut self, media: Option<NowPlaying<'_>>) {
        self.set_commands_enabled(media.is_some());
        // SAFETY: Runs inside an autorelease pool on the main thread; every Cocoa return value is
        // null-checked and the allocated `title` `NSString` is released after insertion.
        objc::rc::autoreleasepool(|| unsafe {
            let Some(info_cls) = Class::get("MPNowPlayingInfoCenter") else {
                return;
            };
            let center: id = msg_send![info_cls, defaultCenter];
            if center == nil {
                return;
            }
            let Some(media) = media else {
                let _: () = msg_send![center, setNowPlayingInfo: nil];
                let _: () = msg_send![center, setPlaybackState: 0usize];
                return;
            };
            let dict: id = msg_send![class!(NSMutableDictionary), dictionary];
            if dict == nil {
                return;
            }
            let set_obj = |val: id, key: *const c_char| {
                let k: id = msg_send![class!(NSString), stringWithUTF8String: key];
                if val != nil && k != nil {
                    let _: () = msg_send![dict, setObject: val forKey: k];
                }
            };
            let ns_num = |v: f64| -> id { msg_send![class!(NSNumber), numberWithDouble: v] };
            let state = media.state;
            let title = NSString::alloc(nil).init_str(&media.title);
            if title != nil {
                set_obj(title, c"title".as_ptr());
                let _: () = msg_send![title, release];
            }
            let media_type = if media.is_video { 2. } else { 1. };
            set_obj(
                ns_num(media_type),
                c"MPNowPlayingInfoPropertyMediaType".as_ptr(),
            );
            if state.duration.is_finite() && state.duration > 0. {
                set_obj(ns_num(state.duration), c"playbackDuration".as_ptr());
                let elapsed = if state.time_pos.is_finite() {
                    state.time_pos.max(0.)
                } else {
                    0.
                };
                set_obj(
                    ns_num(elapsed),
                    c"MPNowPlayingInfoPropertyElapsedPlaybackTime".as_ptr(),
                );
            }
            let rate = if state.paused || state.ended || !state.speed.is_finite() {
                0.
            } else {
                state.speed
            };
            set_obj(
                ns_num(rate),
                c"MPNowPlayingInfoPropertyPlaybackRate".as_ptr(),
            );
            let _: () = msg_send![center, setNowPlayingInfo: dict];
            let pb_state: usize = if state.ended {
                3
            } else if state.paused {
                2
            } else {
                1
            };
            let _: () = msg_send![center, setPlaybackState: pb_state];
        });
    }
}

impl Drop for MediaKeyBridge {
    fn drop(&mut self) {
        self.update_now_playing(None);
        // SAFETY: Unregisters `self.target` from the shared command center before releasing our
        // sole owning reference to `self.target` (which frees `self.state` in `dealloc`).
        unsafe {
            for (selector, _) in media_commands() {
                let cmd: id = msg_send![self.command_center, performSelector: selector];
                if cmd != nil {
                    let _: () = msg_send![cmd, removeTarget: self.target];
                }
            }
            let _: () = msg_send![self.target, release];
        }
    }
}

/// Starts a native window drag directly via `-[NSWindow performWindowDragWithEvent:]`.
///
/// Upstream `gpui_platform_macos-0.3.0/src/window.rs:2460-2472` (`MacWindow::start_window_move`)
/// holds its non-reentrant `parking_lot::Mutex` across `performWindowDragWithEvent:`, which
/// deadlocks the main thread as soon as AppKit's modal drag loop fires `windowDidMove:`
/// (`:3469-3471`), and omits the left-mouse-down/drag event guard. Calling AppKit directly
/// avoids holding GPUI's mutex while requiring no synthetic `mouseUp:` hack (`synthetic_drag`
/// now self-terminates via `NSEvent::pressedMouseButtons` at `:4197-4201`).
pub(crate) fn begin_window_drag(window: &gpui::Window) {
    if window.is_fullscreen() {
        return;
    }
    let Some(win) = ns_window(window) else { return };
    // SAFETY: Runs on AppKit's main thread without holding GPUI's `MacWindow` mutex.
    // `StrongPtr::retain` keeps `win` alive across AppKit's nested modal drag loop, and
    // restricting to `NSLeftMouseDown` (1) / `NSLeftMouseDragged` (6) on `win` avoids
    // `NSInternalInconsistencyException`.
    unsafe {
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        let event: id = msg_send![app, currentEvent];
        if event != nil {
            let event_type: usize = msg_send![event, type];
            let source_window: id = msg_send![event, window];
            if matches!(event_type, 1 | 6) && source_window == win {
                let retained_win = objc::rc::StrongPtr::retain(win);
                let _: () = msg_send![*retained_win, performWindowDragWithEvent: event];
            }
        }
    }
}

/// Returns whether AppKit is currently running the native live-resize loop.
///
/// Fit-to-video must not issue a competing `setFrame:` while the user is dragging
/// the window edge. AppKit owns the intermediate frames until the gesture ends.
pub(crate) fn is_window_resizing(window: &gpui::Window) -> bool {
    // SAFETY: `win` is a live main-thread `NSWindow` borrowed from `window`.
    ns_window(window).is_some_and(|win| unsafe {
        let resizing: BOOL = msg_send![win, inLiveResize];
        resizing == YES
    })
}

pub(crate) fn toggle_maximize(window: &gpui::Window) {
    if window.is_fullscreen() {
        window.toggle_fullscreen();
        return;
    }
    window.zoom_window();
}

/// No-op on macOS; Windows cloaks its DWM composition tree before video teardown (#312).
pub(crate) fn hide_window_for_close(_window: &gpui::Window) {}

pub(crate) fn toggle_fullscreen(window: &gpui::Window, always_on_top: bool) {
    if !window.is_fullscreen() {
        sync_window_aspect_lock(window, None);
        if always_on_top {
            set_always_on_top(window, false);
        }
    }
    window.toggle_fullscreen();
}

/// Applies or clears native AppKit `NSWindow.contentAspectRatio` for interactive resize locking.
///
/// Only locks via `contentAspectRatio` when there are no non-video chrome insets (`chrome_w == 0`
/// and `chrome_h == 0`), because AppKit constrains the total content rect rather than an inner
/// sub-rect; non-zero chrome insets settle cleanly via `WindowShell` after drag release.
pub(crate) fn sync_window_aspect_lock(
    window: &gpui::Window,
    lock: Option<super::WindowAspectLock>,
) {
    let Some(win) = ns_window(window) else { return };
    // SAFETY: `win` is a live main-thread `NSWindow` borrowed from `window`.
    unsafe {
        if let Some(lock) = lock
            && !window.is_fullscreen()
            && lock.aspect.is_finite()
            && lock.aspect > 0.0
            && lock.chrome_w <= 0.5
            && lock.chrome_h <= 0.5
        {
            let ratio = NSSize::new(f64::from(lock.aspect), 1.0);
            let _: () = msg_send![win, setContentAspectRatio: ratio];
        } else {
            // AppKit clears `contentAspectRatio` cleanly by setting `resizeIncrements` to `(1, 1)`.
            let _: () = msg_send![win, setResizeIncrements: NSSize::new(1.0, 1.0)];
        }
    }
}

pub(crate) fn exit_fullscreen_unmaximized(window: &gpui::Window) {
    if window.is_fullscreen() {
        window.toggle_fullscreen();
    }
}

/// Prepares a main-thread closure that repositions and resizes the `NSWindow` to GPUI's
/// screen-local top-left `(x, y, w, h)`. Run outside GPUI's `App`/`Window` borrow on
/// `foreground_executor` so synchronous `windowDidResize:` callbacks never re-enter GPUI.
pub(crate) fn prepare_set_window_bounds(
    window: &gpui::Window,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Option<Box<dyn FnOnce()>> {
    if !super::valid_window_bounds_request(window.is_fullscreen(), x, y, w, h) {
        return None;
    }
    // SAFETY: Retains a live `NSWindow` pointer so it remains valid until the deferred task runs.
    let retained_win = unsafe { objc::rc::StrongPtr::retain(ns_window(window)?) };
    Some(Box::new(move || {
        // SAFETY: Executed on AppKit's main thread inside an autorelease pool; `retained_win`
        // keeps `win` alive and all queried `NSScreen` pointers are null-checked.
        objc::rc::autoreleasepool(|| unsafe {
            const NS_FULL_SCREEN_WINDOW_MASK: usize = 1 << 14;
            let win = *retained_win;
            let visible: BOOL = msg_send![win, isVisible];
            let resizing: BOOL = msg_send![win, inLiveResize];
            if visible == NO || resizing == YES {
                return;
            }
            let style_mask: usize = msg_send![win, styleMask];
            if (style_mask & NS_FULL_SCREEN_WINDOW_MASK) != 0 {
                return;
            }
            let mut screen: id = msg_send![win, screen];
            if screen == nil {
                screen = msg_send![class!(NSScreen), mainScreen];
            }
            if screen == nil {
                return;
            }
            let screen_frame: NSRect = msg_send![screen, frame];
            let (cx, cy, cw, ch) = super::macos_cocoa_frame(
                (
                    screen_frame.origin.x,
                    screen_frame.origin.y,
                    screen_frame.size.height,
                ),
                (x, y, w, h),
            );
            let rect = NSRect::new(NSPoint::new(cx, cy), NSSize::new(cw, ch));
            // Ensure any prior `contentAspectRatio` lock cannot shrink or distort programmatic
            // `setFrame:` targets below `MIN_WINDOW_SIZE`; `WindowShell::sync_window_fit`
            // immediately re-applies the active lock once `setFrame:` completes.
            let _: () = msg_send![win, setResizeIncrements: NSSize::new(1.0, 1.0)];
            let _: () = msg_send![win, setFrame: rect display: YES animate: NO];
        });
    }))
}

pub(crate) fn sync_fullscreen_shell(window: &gpui::Window, fullscreen: bool, always_on_top: bool) {
    if fullscreen {
        window.set_native_titlebar_visibility(true);
    } else if always_on_top {
        set_always_on_top(window, true);
    }
}

pub(crate) fn titlebar_double_click(window: &gpui::Window) {
    window.titlebar_double_click();
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn synth_key_up(
    window: &gpui::Window,
    button: gpui::KeyboardButton,
) -> Option<Box<dyn FnOnce() -> bool>> {
    use cocoa::appkit::NSEventType::NSKeyUp;

    // SAFETY: The control callback runs on the main thread. Retain the exact
    // GPUI view and check that it didn't detach during key-down dispatch.
    let view = unsafe { objc::rc::StrongPtr::retain(ns_view(window)?) };
    let win = unsafe { objc::rc::StrongPtr::retain(ns_window(window)?) };
    Some(Box::new(move || unsafe {
        let (view, win) = (*view, *win);
        let current: id = msg_send![view, window];
        if current != win {
            return false;
        }
        let (chars, code) = match button {
            gpui::KeyboardButton::Enter => (c"\r", 36u16),
            gpui::KeyboardButton::Space => (c" ", 49u16),
        };
        let text: id = msg_send![class!(NSString), stringWithUTF8String: chars.as_ptr()];
        if text == nil {
            return false;
        }
        let number: isize = msg_send![win, windowNumber];
        let event: id = msg_send![class!(NSEvent), keyEventWithType: NSKeyUp
            location: NSPoint::new(0., 0.) modifierFlags: 0u64 timestamp: 0.0f64
            windowNumber: number context: nil characters: text charactersIgnoringModifiers: text
            isARepeat: NO keyCode: code];
        if event == nil {
            return false;
        }
        let _: () = msg_send![view, keyUp: event];
        true
    }))
}

/// Feed GPUI's view pointer events in top-left window points.
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn synth_mouse(
    window: &gpui::Window,
    _: &gpui::App,
    action: super::SyntheticMouse,
    x: f64,
    y: f64,
) -> Option<Box<dyn FnOnce() -> bool>> {
    unsafe extern "C" {
        fn CGEventCreateCopy(event: *mut c_void) -> *mut c_void;
        fn CGEventSetType(event: *mut c_void, ty: u32);
        fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
    }
    // SAFETY: Retains the live AppKit view and window until the deferred main-thread task runs.
    let view = unsafe { objc::rc::StrongPtr::retain(ns_view(window)?) };
    // SAFETY: `ns_window(window)` is a live `NSWindow` on the main thread.
    let win = unsafe { objc::rc::StrongPtr::retain(ns_window(window)?) };
    // SAFETY: Runs on the main thread; verifies `view` is still attached to `win` and releases
    // any copied `CGEvent` via `CFRelease` before returning.
    Some(Box::new(move || unsafe {
        let (view, win) = (*view, *win);
        let current: id = msg_send![view, window];
        if current != win {
            return false;
        }
        let content: id = msg_send![win, contentView];
        let frame: NSRect = msg_send![content, frame];
        let loc = NSPoint::new(x, frame.size.height - y);
        let number: isize = msg_send![win, windowNumber];
        let flags: u64 = match action {
            SyntheticMouse::ToggleClick => 1 << 20, // NSEventModifierFlagCommand
            SyntheticMouse::ShiftClick => 1 << 17,  // NSEventModifierFlagShift
            _ => 0,
        };
        let make = |ty: u64, clicks: isize| -> id {
            msg_send![class!(NSEvent), mouseEventWithType: ty location: loc modifierFlags: flags
                timestamp: 0.0f64 windowNumber: number context: nil eventNumber: 0isize
                clickCount: clicks pressure: 1.0f32]
        };
        use super::SyntheticMouse;
        // An unpressed mouseMoved during a drag would end GPUI's scrub.
        if !matches!(action, SyntheticMouse::DragMove | SyntheticMouse::DragEnd) {
            let _: () = msg_send![view, mouseMoved: make(5, 0)];
        }
        match action {
            SyntheticMouse::Move => {}
            SyntheticMouse::Wheel(ticks) => {
                // Keep AppKit's window number and window-local location. Send
                // the copy only to this view, never to the system event stream.
                let mouse = make(5, 0);
                let original: *mut c_void = msg_send![mouse, CGEvent];
                if original.is_null() {
                    return false;
                }
                let cg = CGEventCreateCopy(original);
                if cg.is_null() {
                    return false;
                }
                // kCGEventScrollWheel, kCGScrollWheelEventDeltaAxis1 (lines).
                CGEventSetType(cg, 22);
                CGEventSetIntegerValueField(cg, 11, i64::from(ticks) * 3);
                let event: id = msg_send![class!(NSEvent), eventWithCGEvent: cg];
                CFRelease(cg);
                if event == nil {
                    return false;
                }
                let _: () = msg_send![view, scrollWheel: event];
            }
            SyntheticMouse::DragStart => {
                let _: () = msg_send![view, mouseDown: make(1, 1)];
            }
            SyntheticMouse::DragMove => {
                let _: () = msg_send![view, mouseDragged: make(6, 1)];
            }
            SyntheticMouse::DragEnd => {
                let _: () = msg_send![view, mouseUp: make(2, 1)];
            }
            SyntheticMouse::Click
            | SyntheticMouse::DoubleClick
            | SyntheticMouse::ToggleClick
            | SyntheticMouse::ShiftClick => {
                let count = if action == SyntheticMouse::DoubleClick {
                    2
                } else {
                    1
                };
                for i in 1..=count {
                    let _: () = msg_send![view, mouseDown: make(1, i)];
                    let _: () = msg_send![view, mouseUp: make(2, i)];
                }
            }
            SyntheticMouse::RightClick => {
                // AppKit's synthetic event initializer reports buttonNumber 0
                // even for rightMouseDown. GPUI reads the field, not the type.
                let right = |ty| -> id {
                    let event = make(ty, 1);
                    let cg: *mut c_void = msg_send![event, CGEvent];
                    if cg.is_null() {
                        return nil;
                    }
                    // kCGMouseEventButtonNumber = 3, kCGMouseButtonRight = 1.
                    CGEventSetIntegerValueField(cg, 3, 1);
                    msg_send![class!(NSEvent), eventWithCGEvent: cg]
                };
                let (down, up) = (right(3), right(4));
                if down == nil || up == nil {
                    return false;
                }
                let _: () = msg_send![view, rightMouseDown: down];
                let _: () = msg_send![view, rightMouseUp: up];
            }
        }
        true
    }))
}

#[cfg(test)]
mod tests {
    use super::{floating_collection_behavior, should_strip_menu_key_equivalent};

    #[test]
    fn rollover_matches_only_the_native_three_button_tracking_area() {
        use cocoa::foundation::{NSPoint, NSRect, NSSize};
        let rect = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let close = rect(12., 7., 14., 14.);
        let zoom = rect(58., 7., 14., 14.);
        let matches = |area| super::is_lights_area(area, close, zoom);
        assert!(matches(rect(12., 7., 60., 14.)));
        assert!(!matches(rect(12., 8., 60., 14.)));
        assert!(!matches(zoom));
        assert!(!matches(rect(50., -1., 30., 30.)));
        assert!(!matches(rect(0., 0., 900., 32.)));
    }

    #[test]
    fn native_light_diameter_matches_square_and_legacy_frames() {
        assert_eq!(super::native_light_diameter(14.0, 14.0), 14.0);
        assert_eq!(super::native_light_diameter(14.0, 16.0), 12.0);
    }

    #[test]
    fn floating_preserves_unrelated_space_flags_and_excludes_conflicting_roles() {
        let stationary = 1 << 4;
        let move_to_active = 1 << 1;
        for full_screen_role in [0, 1 << 7, 1 << 8, 1 << 9] {
            let original = stationary | move_to_active | full_screen_role;
            let floating = floating_collection_behavior(original);
            assert_eq!(floating, stationary | 1 | (1 << 8));
            assert_eq!(floating_collection_behavior(floating), floating);
        }
    }

    #[test]
    fn menu_key_equivalent_filter_strips_unmodified_and_literal_names_while_preserving_chords() {
        const CMD: usize = 1 << 20;
        assert!(!should_strip_menu_key_equivalent("", 0));
        assert!(should_strip_menu_key_equivalent(" ", 0));
        assert!(should_strip_menu_key_equivalent("q", 0));
        assert!(should_strip_menu_key_equivalent("\u{f702}", 0));
        assert!(should_strip_menu_key_equivalent("tab", 0));
        assert!(should_strip_menu_key_equivalent("tab", CMD));
        assert!(should_strip_menu_key_equivalent("enter", CMD));
        assert!(!should_strip_menu_key_equivalent("q", CMD));
        assert!(!should_strip_menu_key_equivalent(",", CMD));
        assert!(!should_strip_menu_key_equivalent("o", CMD));
    }
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    static NSWorkspaceDesktopImageScalingKey: id;
    static NSWorkspaceDesktopImageAllowClippingKey: id;
}

/// Sets the desktop picture on every connected display (current Space), filling the screen.
/// AppKit requires the main thread.
pub(crate) fn set_desktop_background(source: &LocalPhoto, cancelled: &AtomicBool) -> bool {
    const NS_IMAGE_SCALE_PROPORTIONALLY_UP_OR_DOWN: usize = 3;
    let bytes = source.path().as_os_str().as_bytes();
    // SAFETY: runs on the AppKit main thread. The CFURL is toll-free bridged and released after
    // the synchronous calls, and every other object belongs to this autorelease pool.
    objc::rc::autoreleasepool(|| unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            false,
        );
        if url.is_null() {
            return false;
        }
        let scaling: id = msg_send![class!(NSNumber),
            numberWithUnsignedInteger: NS_IMAGE_SCALE_PROPORTIONALLY_UP_OR_DOWN];
        let clipping: id = msg_send![class!(NSNumber), numberWithBool: YES];
        let options: id = msg_send![class!(NSMutableDictionary), dictionary];
        let _: () =
            msg_send![options, setObject: scaling forKey: NSWorkspaceDesktopImageScalingKey];
        let _: () =
            msg_send![options, setObject: clipping forKey: NSWorkspaceDesktopImageAllowClippingKey];
        let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
        let screens: id = msg_send![class!(NSScreen), screens];
        let count: usize = msg_send![screens, count];
        let mut ok = count > 0;
        for index in 0..count {
            let screen: id = msg_send![screens, objectAtIndex: index];
            // AppKit takes a path, not a handle. Recheck even between displays.
            ok &= super::photo_transfer::with_desktop_photo(source, cancelled, || {
                let set: BOOL = msg_send![workspace, setDesktopImageURL: url as id
                    forScreen: screen options: options error: ptr::null_mut::<id>()];
                set == YES
            });
        }
        CFRelease(url);
        ok
    })
}

/// Moves a verified local photo file to the macOS Trash via
/// `-[NSFileManager trashItemAtURL:resultingItemURL:error:]`.
///
/// Uses a dedicated `NSFileManager` instance per call inside a local autorelease pool
/// so it is safe to invoke off the main thread. Never permanently unlinks files when
/// a volume does not support Trash.
pub(super) fn trash_local_photo(path: &std::path::Path) -> Result<(), super::TrashError> {
    trash_local_photo_returning_resulting(path).map(|_| ())
}

fn trash_local_photo_returning_resulting(
    path: &std::path::Path,
) -> Result<Option<std::path::PathBuf>, super::TrashError> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(super::TrashError::Changed);
    }
    // SAFETY: Runs inside a dedicated autorelease pool with a fresh thread-local
    // `NSFileManager` instance (`new` paired with `release`) and a `CFURL` paired
    // with `CFRelease`. Out-pointers `resulting` and `err` are initialized to `nil`.
    objc::rc::autoreleasepool(|| unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            false,
        );
        if url.is_null() {
            return Err(super::TrashError::Failed);
        }
        let fm: id = msg_send![class!(NSFileManager), new];
        if fm == nil {
            CFRelease(url);
            return Err(super::TrashError::Failed);
        }
        #[cfg(test)]
        let mut resulting: id = nil;
        #[cfg(test)]
        let resulting_ptr: *mut id = &mut resulting;
        #[cfg(not(test))]
        let resulting_ptr: *mut id = ptr::null_mut();
        let mut err: id = nil;
        let ok: BOOL = msg_send![
            fm,
            trashItemAtURL: url as id
            resultingItemURL: resulting_ptr
            error: &mut err as *mut id
        ];
        let result = if ok == YES {
            #[cfg(test)]
            let trashed_path = if resulting != nil {
                let ns_path: id = msg_send![resulting, path];
                nsstring_to_string(ns_path).map(std::path::PathBuf::from)
            } else {
                None
            };
            #[cfg(not(test))]
            let trashed_path = None;
            Ok(trashed_path)
        } else {
            let (domain, code) = if err != nil {
                let domain_ns: id = msg_send![err, domain];
                let code: isize = msg_send![err, code];
                (nsstring_to_string(domain_ns), code)
            } else {
                (None, 0)
            };
            log::warn!(
                "moving photo to macOS Trash failed: domain={} code={code}",
                domain.as_deref().unwrap_or("unknown")
            );
            Err(super::trash::classify_macos_trash_error_code(
                domain.as_deref(),
                code,
            ))
        };
        let _: () = msg_send![fm, release];
        CFRelease(url);
        result
    })
}

#[cfg(test)]
mod trash_tests {
    use super::*;

    #[test]
    fn macos_trash_moves_temp_photo_to_trash_and_cleans_up() {
        let dir =
            std::env::temp_dir().join(format!("iris-macos-trash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let photo = dir.join("sample.jpg");
        std::fs::write(&photo, b"\xFF\xD8\xFF\xD9").unwrap();
        let captured = LocalPhoto::capture(photo.clone(), None).unwrap();

        match trash_local_photo_returning_resulting(captured.path()) {
            Ok(trashed_path) => {
                assert!(
                    !photo.exists(),
                    "trashed photo must no longer exist at original path"
                );
                if let Some(in_trash) = trashed_path {
                    assert!(in_trash.is_file());
                    let _ = std::fs::remove_file(in_trash);
                }
            }
            // Sandboxed/CI temp volumes without a Trash folder must fail cleanly and keep original.
            Err(super::super::TrashError::UnsupportedVolume) => {
                assert!(photo.is_file());
            }
            Err(other) => panic!("unexpected macOS trash error: {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// GPUI 0.3 flattens cancelled and momentum events into Moved, and reports
/// logical scrolling deltas. Normalize to finger motion only for source swipes.
pub(crate) fn trackpad_phase(phase: gpui::TouchPhase) -> (gpui::TouchPhase, f64) {
    // SAFETY: called synchronously in the main-thread scroll handler. NSEvent
    // is borrowed for this callback only. Check its type before scroll selectors.
    unsafe {
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        let ev: id = msg_send![app, currentEvent];
        if ev != nil {
            let kind: usize = msg_send![ev, type];
            if kind == 22 {
                let inverted: BOOL = msg_send![ev, isDirectionInvertedFromDevice];
                let native: usize = msg_send![ev, phase];
                let phase = if native & 16 != 0 {
                    gpui::TouchPhase::Cancelled
                } else {
                    phase
                };
                return (phase, if inverted == YES { 1. } else { -1. });
            }
        }
    }
    (phase, 1.)
}
