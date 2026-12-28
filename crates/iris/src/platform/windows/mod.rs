//! Windows native window, sleep prevention, WIC thumbnail, GDI capture, and
//! same-user named pipe helpers.

mod appearance;
mod dialogs;
mod drop_target;
mod pdf;
mod photo;
pub(super) mod photo_transfer;
pub(crate) mod pipe;
mod smtc;
mod subclass;
#[cfg(any(debug_assertions, feature = "devtools"))]
mod synth;
mod trash;
mod wic;
mod window_ops;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, HMONITOR, MONITORINFO},
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    UI::WindowsAndMessaging::GetClientRect,
};

pub(crate) use appearance::{
    sync_window_appearance, sync_window_appearance_with_border, sync_window_icon,
};
pub(crate) use dialogs::set_desktop_background;
pub(super) use dialogs::{
    clear_os_recent_documents, is_safe_mode_shift_held, known_screenshot_dir,
    prompt_safe_mode_choice, show_profile_error, show_safe_mode_instance_conflict,
    system_locale_tag,
};
pub(super) use drop_target::install_external_drop_target;
pub(super) use pdf::render_pdf_page;
pub(crate) use photo::{PhotoPixels, decode_photo, decode_photo_bytes};
pub(crate) use smtc::MediaKeyBridge;
pub(crate) use subclass::{
    WinVideoHost, is_window_resizing, sync_window_aspect_lock, touchscreen_pinches,
};
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) use synth::{snapshot_window, synth_key_up, synth_mouse, window_visibility};
pub(super) use trash::trash_local_photo;
pub(super) use wic::{decode_thumbnail_wic, decode_thumbnail_wic_bytes};
pub(crate) use window_ops::{
    SleepPreventer, begin_window_drag, enter_fullscreen_on_display, exit_fullscreen_unmaximized,
    hide_window_for_close, is_cursor_inside_window, prepare_move_window_to_display,
    prepare_set_window_bounds, set_always_on_top, set_cursor_hidden, sync_fullscreen_shell,
    titlebar_double_click, toggle_fullscreen, toggle_maximize,
};

#[link(name = "user32")]
unsafe extern "system" {
    pub(super) fn GetDpiForWindow(hwnd: HWND) -> u32;
    pub(super) fn GetSystemMetricsForDpi(nindex: i32, dpi: u32) -> i32;
}

#[link(name = "shcore")]
unsafe extern "system" {
    pub(super) fn GetDpiForMonitor(
        hmonitor: windows::Win32::Graphics::Gdi::HMONITOR,
        dpi_type: i32,
        dpi_x: *mut u32,
        dpi_y: *mut u32,
    ) -> i32;
}

pub(super) fn hwnd(window: &gpui::Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

pub(super) struct ComScope(pub(super) bool);

impl ComScope {
    pub(super) fn enter() -> Option<Self> {
        // SAFETY: Balanced by `ComScope::drop` strictly when `CoInitializeEx` returns `S_OK`/`S_FALSE`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        match crate::platform::classify_com_init_hr(hr.0) {
            crate::platform::ComInitAction::ProceedAndUninit => Some(Self(true)),
            crate::platform::ComInitAction::ProceedWithoutUninit => Some(Self(false)),
            crate::platform::ComInitAction::Abort => None,
        }
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances a `S_OK` / `S_FALSE` `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) fn encode_wide_path(path: &std::path::Path) -> Option<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    Some(wide)
}

/// GPUI's viewport uses the client area. `GetWindowRect` also includes invisible
/// resize borders, so using it as a pixel origin shifts 1:1 photo samples.
pub(super) fn client_screen_rect(hwnd: HWND) -> Option<RECT> {
    let mut client = RECT::default();
    // SAFETY: Both points and the RECT are writable stack storage. No handles escape.
    unsafe {
        GetClientRect(hwnd, &mut client).ok()?;
        let mut tl = POINT {
            x: client.left,
            y: client.top,
        };
        let mut br = POINT {
            x: client.right,
            y: client.bottom,
        };
        if !ClientToScreen(hwnd, &mut tl).as_bool() || !ClientToScreen(hwnd, &mut br).as_bool() {
            return None;
        }
        Some(RECT {
            left: tl.x,
            top: tl.y,
            right: br.x,
            bottom: br.y,
        })
    }
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    if monitor.is_invalid() {
        return None;
    }
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `mi` is stack-allocated and initialized with `cbSize`.
    unsafe { GetMonitorInfoW(monitor, &mut mi).as_bool() }.then_some(mi)
}

/// Computes the centered physical outer rect for moving a windowed frame onto `work`,
/// clamping width and height so a larger-monitor window stays unambiguously on the target display.
fn centered_window_rect_on_work_area(current: RECT, work: RECT) -> (i32, i32, i32, i32) {
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let w = (current.right - current.left).max(1).min(work_w);
    let h = (current.bottom - current.top).max(1).min(work_h);
    let x = work.left + ((work_w - w) / 2).max(0);
    let y = work.top + ((work_h - h) / 2).max(0);
    (x, y, w, h)
}

pub(crate) fn next_traffic_light_slot(
    _window: &gpui::Window,
) -> Option<crate::platform::NativeLightSlot> {
    None
}

pub(crate) fn sync_pin_hover(_window: &gpui::Window, _inside: bool) {}

pub(crate) fn sync_traffic_lights(_window: &gpui::Window, _visible: bool, _titlebar_h: f32) {}

pub(crate) fn mark_app_menus_dirty() {}

pub(crate) fn sync_app_menus() {}
