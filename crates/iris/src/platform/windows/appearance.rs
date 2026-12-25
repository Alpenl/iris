//! Windows DWM dark-mode / border appearance, DPI-aware icon binding,
//! and Win11 composition accent suppression.

use windows::Win32::{
    Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{
        ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, SM_CXICON,
        SM_CXSMICON, SM_CYICON, SM_CYSMICON, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowPos, WM_SETICON,
    },
};
use windows::core::PCWSTR;

use super::{GetDpiForWindow, GetSystemMetricsForDpi, hwnd};

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: HWND,
        dw_attribute: u32,
        pv_attribute: *const std::ffi::c_void,
        cb_attribute: u32,
    ) -> i32;
}

fn load_app_icon(hinst: HINSTANCE, w: i32, h: i32) -> Option<HANDLE> {
    let flags = if w > 0 && h > 0 {
        LR_SHARED
    } else {
        LR_DEFAULTSIZE | LR_SHARED
    };
    let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
    // SAFETY: `hinst` is the current module handle; resource ID `1` is embedded by `build.rs`
    // and `LR_SHARED` returns a system-managed handle that must not be destroyed.
    unsafe { LoadImageW(Some(hinst), res_id, IMAGE_ICON, w.max(0), h.max(0), flags).ok() }
}

/// Binds DPI-matched large (`ICON_BIG`) and small (`ICON_SMALL`) app icons from
/// executable resource ID `1` onto the main Win32 HWND (GPUI's `WNDCLASSW` only
/// registers a single `hIcon` without `hIconSm` or `WM_SETICON`).
pub(crate) fn sync_window_icon(window: &gpui::Window) {
    let Some(hwnd) = hwnd(window) else { return };
    // SAFETY: `GetModuleHandleW(null)` returns the current executable module handle;
    // `GetDpiForWindow` / `GetSystemMetricsForDpi` / `SendMessageW(WM_SETICON)` operate
    // on the live main-thread `hwnd`.
    unsafe {
        let module = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        if module.is_null() {
            return;
        }
        let hinst = HINSTANCE(module);
        let dpi = match GetDpiForWindow(hwnd) {
            0 => 96,
            d => d,
        };
        let big_w = GetSystemMetricsForDpi(SM_CXICON.0, dpi);
        let big_h = GetSystemMetricsForDpi(SM_CYICON.0, dpi);
        let small_w = GetSystemMetricsForDpi(SM_CXSMICON.0, dpi);
        let small_h = GetSystemMetricsForDpi(SM_CYSMICON.0, dpi);
        if let Some(icon_big) = load_app_icon(hinst, big_w, big_h) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(icon_big.0 as isize)),
            );
        }
        if let Some(icon_small) = load_app_icon(hinst, small_w, small_h) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(icon_small.0 as isize)),
            );
        }
    }
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut std::ffi::c_void,
    cb_data: usize,
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

/// Remove the Win11 accent tint applied by GPUI Transparent without changing the D3D clear color.
pub(super) fn disable_window_composition_accent(hwnd: HWND) {
    type SetWindowCompositionAttributeFn =
        unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;
    // SAFETY: `user32.dll` is loaded in every GUI Win32 process; `GetProcAddress` returns
    // `None` on builds without the undocumented export. Both structs live through the call.
    unsafe {
        let user32 = windows_sys::Win32::System::LibraryLoader::GetModuleHandleA(
            c"user32.dll".as_ptr().cast(),
        );
        if user32.is_null() {
            return;
        }
        let Some(raw) = windows_sys::Win32::System::LibraryLoader::GetProcAddress(
            user32,
            c"SetWindowCompositionAttribute".as_ptr().cast(),
        ) else {
            return;
        };
        let set_attr = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            SetWindowCompositionAttributeFn,
        >(raw);
        let accent = AccentPolicy {
            accent_state: 0, // ACCENT_DISABLED
            accent_flags: 2,
            gradient_color: 0,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: 0x13, // WCA_ACCENT_POLICY
            pv_data: (&raw const accent).cast_mut().cast(),
            cb_data: std::mem::size_of::<AccentPolicy>(),
        };
        let _ = set_attr(hwnd, &mut data);
    }
}

/// Syncs Win32 `DWMWA_USE_IMMERSIVE_DARK_MODE` and Win11 `DWMWA_BORDER_COLOR`
/// (`34`), returning `true` when DWM accepted the native 1px frame border color.
///
/// Retained on Windows because `gpui_platform_windows` 0.3.0 leaves
/// `Platform::set_window_appearance` as a no-op and re-applies system dark mode in
/// `ImmersiveColorSet` (`events.rs`).
pub(crate) fn sync_window_appearance_with_border(
    window: &gpui::Window,
    dark: bool,
    border_color: u32,
    _cx: &gpui::App,
) -> bool {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1: u32 = 19;
    const DWMWA_BORDER_COLOR: u32 = 34;
    let Some(hwnd) = hwnd(window) else {
        return false;
    };
    let enabled: i32 = i32::from(dark);
    let size = std::mem::size_of::<i32>() as u32;
    // SAFETY: `hwnd` is a live main-thread window handle; `enabled` and `border_color` are
    // stack scalars whose exact sizes are passed to `DwmSetWindowAttribute`.
    unsafe {
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const enabled).cast(),
            size,
        );
        if hr < 0 {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1,
                (&raw const enabled).cast(),
                size,
            );
        }
        let border_hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border_color).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        border_hr >= 0
    }
}

pub(crate) fn sync_window_appearance(window: &gpui::Window, dark: bool, cx: &gpui::App) {
    let border_color = crate::platform::resolve_window_border_colorref(
        &crate::theme::ThemeTokens::of(cx),
        window.is_fullscreen(),
    );
    let _ = sync_window_appearance_with_border(window, dark, border_color, cx);
}

#[cfg(test)]
mod tests {
    #[test]
    fn accent_policy_abi_layout_matches_win32_wca_accent_policy() {
        assert_eq!(std::mem::size_of::<super::AccentPolicy>(), 16);
        assert_eq!(
            std::mem::size_of::<super::WindowCompositionAttribData>(),
            std::mem::size_of::<usize>() * 3
        );
    }
}
