//! Sample only Shift, once, before opening the selected profile. No event
//! taps, input synthesis, polling or background listeners.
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

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn held() -> bool {
    // Wayland does not offer a pre-focus global keyboard query. The
    // recovery window can read its own modifiers and --safe-mode works
    // independently of compositor focus.
    false
}
