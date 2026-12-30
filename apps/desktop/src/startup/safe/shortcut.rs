//! Sample only Shift, once, before opening the selected profile. No event
//! taps, input synthesis, polling or background listeners.
#[cfg(any(test, target_os = "linux"))]
use std::ffi::OsStr;

#[cfg(target_os = "macos")]
pub(super) fn held() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceFlagsState(state_id: i32) -> u64;
    }
    // SAFETY: Combined session state is a documented integer query with no
    // pointer arguments. Keep only kCGEventFlagMaskShift.
    unsafe { CGEventSourceFlagsState(0) & (1 << 17) != 0 }
}

#[cfg(windows)]
pub(super) fn held() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(virtual_key: i32) -> i16;
    }
    // SAFETY: VK_SHIFT is a documented scalar query. Only the high bit
    // describes the current key state, regardless of previous presses.
    unsafe { GetAsyncKeyState(0x10) < 0 }
}

#[cfg(any(test, target_os = "linux"))]
fn x11_session_active(display: Option<&OsStr>, wayland: Option<&OsStr>) -> bool {
    let has_display = display.is_some_and(|v| !v.is_empty());
    let has_wayland = wayland.is_some_and(|v| !v.is_empty());
    has_display && !has_wayland
}

#[cfg(any(test, target_os = "linux"))]
fn shift_pressed_in_keymap(keymap: &[u8; 32], left_shift: u8, right_shift: u8) -> bool {
    let bit = |code: u8| {
        if code == 0 {
            return false;
        }
        let byte = usize::from(code >> 3);
        let mask = 1u8 << (code & 7);
        (keymap[byte] & mask) != 0
    };
    bit(left_shift) || bit(right_shift)
}

#[cfg(target_os = "linux")]
pub(super) fn held() -> bool {
    use std::ffi::{c_char, c_int, c_ulong, c_void};

    // Wayland offers no pre-focus global keyboard query; stay fail-safe there
    // and rely on --safe-mode + consecutive-crash recovery + window modifiers.
    if !x11_session_active(
        std::env::var_os("DISPLAY").as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
    ) {
        return false;
    }

    const RTLD_LAZY: c_int = 1;
    const XK_SHIFT_L: c_ulong = 0xffe1;
    const XK_SHIFT_R: c_ulong = 0xffe2;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    type OpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type QueryKeymapFn = unsafe extern "C" fn(*mut c_void, *mut c_char) -> c_int;
    type KeysymToKeycodeFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> u8;
    type CloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;

    // SAFETY: Runtime lookup of standard libX11 symbols; every pointer is null-checked
    // before use, display is closed and dlopen handle is released before returning.
    unsafe {
        let lib = dlopen(c"libX11.so.6".as_ptr(), RTLD_LAZY);
        if lib.is_null() {
            return false;
        }
        let open_ptr = dlsym(lib, c"XOpenDisplay".as_ptr());
        let query_ptr = dlsym(lib, c"XQueryKeymap".as_ptr());
        let keycode_ptr = dlsym(lib, c"XKeysymToKeycode".as_ptr());
        let close_ptr = dlsym(lib, c"XCloseDisplay".as_ptr());
        if open_ptr.is_null() || query_ptr.is_null() || keycode_ptr.is_null() || close_ptr.is_null()
        {
            dlclose(lib);
            return false;
        }
        let x_open_display: OpenDisplayFn = std::mem::transmute(open_ptr);
        let x_query_keymap: QueryKeymapFn = std::mem::transmute(query_ptr);
        let x_keysym_to_keycode: KeysymToKeycodeFn = std::mem::transmute(keycode_ptr);
        let x_close_display: CloseDisplayFn = std::mem::transmute(close_ptr);

        let display = x_open_display(std::ptr::null());
        if display.is_null() {
            dlclose(lib);
            return false;
        }
        let mut keymap = [0u8; 32];
        x_query_keymap(display, keymap.as_mut_ptr().cast::<c_char>());
        let left = x_keysym_to_keycode(display, XK_SHIFT_L);
        let right = x_keysym_to_keycode(display, XK_SHIFT_R);
        x_close_display(display);
        dlclose(lib);
        shift_pressed_in_keymap(&keymap, left, right)
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(super) fn held() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_probe_runs_only_when_display_is_set_without_wayland() {
        assert!(x11_session_active(Some(OsStr::new(":0")), None));
        assert!(x11_session_active(
            Some(OsStr::new(":99")),
            Some(OsStr::new(""))
        ));
        assert!(!x11_session_active(
            Some(OsStr::new(":0")),
            Some(OsStr::new("wayland-0"))
        ));
        assert!(!x11_session_active(None, Some(OsStr::new("wayland-0"))));
        assert!(!x11_session_active(None, None));
        assert!(!x11_session_active(Some(OsStr::new("")), None));
    }

    #[test]
    fn x11_keymap_bit_decoding_detects_left_or_right_shift_only() {
        let mut map = [0u8; 32];
        assert!(!shift_pressed_in_keymap(&map, 50, 62));
        // Keycode 0 is invalid/unmapped and must never match bit 0 even if set.
        map[0] = 1;
        assert!(!shift_pressed_in_keymap(&map, 0, 0));
        // Left Shift = keycode 50 -> byte 6, bit 2.
        map[50 >> 3] |= 1 << (50 & 7);
        assert!(shift_pressed_in_keymap(&map, 50, 62));
        // Right Shift = keycode 62 -> byte 7, bit 6.
        let mut right = [0u8; 32];
        right[62 >> 3] |= 1 << (62 & 7);
        assert!(shift_pressed_in_keymap(&right, 50, 62));
        assert!(!shift_pressed_in_keymap(&right, 50, 0));
    }
}
