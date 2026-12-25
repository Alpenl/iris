//! Win32 window state operations: cursor visibility, hover hit-testing, always-on-top,
//! display sleep prevention, drag move, maximize/fullscreen transitions, and display moves.

use std::sync::atomic::AtomicUsize;

use gpui::DisplayId;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_CLOAK, DwmFlush, DwmSetWindowAttribute},
        Gdi::{
            ClientToScreen, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
            MonitorFromWindow,
        },
    },
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
    },
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON},
        Shell::{ITaskbarList2, TaskbarList},
        WindowsAndMessaging::*,
    },
};
use windows::core::Result as WinResult;

use super::{GetDpiForWindow, client_screen_rect, hwnd, subclass};
use crate::platform::{
    step_sleep_preventer_refcount, valid_window_bounds_request, win32_outer_rect_for_client,
};

/// GPUI 0.3.0's hide-until-movement has no programmatic restore on Windows. Balance
/// the UI thread's display count once per transition, including keyboard-only exits.
pub(crate) fn set_cursor_hidden(hidden: bool) {
    // SAFETY: IrisWindow owns the matching increment on this same UI thread.
    unsafe {
        ShowCursor(!hidden);
    }
}

/// Returns whether the live Win32 cursor currently lies within `window`'s visible client
/// bounds (covering the GPUI viewport, `WindowControlArea` caption buttons, and 4px `HTTOP`
/// edge without invisible DWM shadow margins) and is not obscured by another window.
///
/// Retained on Windows because `gpui_platform_windows` 0.3.0's `handle_mouse_leave_msg`
/// flips `hovered` on client↔non-client (`WindowControlArea` / `HTTOP`) transitions without
/// dispatching `MouseExitEvent`.
pub(crate) fn is_cursor_inside_window(window: &gpui::Window) -> bool {
    let Some(hwnd) = hwnd(window) else {
        return window.is_window_hovered();
    };
    // SAFETY: `hwnd` is a live main-thread window borrowed from `window`; `cursor` is stack storage.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor).is_err() {
            return window.is_window_hovered();
        }
        let Some(rect) = client_screen_rect(hwnd) else {
            return window.is_window_hovered();
        };
        if cursor.x < rect.left
            || cursor.x >= rect.right
            || cursor.y < rect.top
            || cursor.y >= rect.bottom
        {
            return false;
        }
        let hit = WindowFromPoint(cursor);
        hit == hwnd || (!hit.0.is_null() && GetAncestor(hit, GA_ROOT) == hwnd)
    }
}

pub(crate) fn set_always_on_top(window: &gpui::Window, on: bool) {
    if let Some(top_hwnd) = hwnd(window) {
        let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        // SAFETY: `top_hwnd` is a live window owned by this UI thread; only Z-order changes.
        unsafe {
            let _ = SetWindowPos(
                top_hwnd,
                Some(after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

static ACTIVE_SLEEP_PREVENTERS: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
pub(crate) struct SleepPreventer {
    active: bool,
}

impl SleepPreventer {
    pub(crate) fn new() -> Self {
        Self { active: false }
    }

    pub(crate) fn set_active(&mut self, active: bool) {
        let Some(edge) =
            step_sleep_preventer_refcount(&ACTIVE_SLEEP_PREVENTERS, &mut self.active, active)
        else {
            return;
        };
        // SAFETY: `SetThreadExecutionState` updates this thread's power flags using plain bitmasks.
        unsafe {
            let flags = if edge {
                ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
            } else {
                ES_CONTINUOUS
            };
            let _ = SetThreadExecutionState(flags);
        }
    }
}

impl Drop for SleepPreventer {
    fn drop(&mut self) {
        self.set_active(false);
    }
}

/// Win32 drag fallback (`gpui_platform_windows` 0.3.0 does not implement `start_window_move`).
pub(crate) fn begin_window_drag(window: &gpui::Window) {
    if let Some(hwnd) = hwnd(window) {
        // SAFETY: `hwnd` is a live main-thread window; queries physical mouse button state before
        // releasing capture and posting `WM_SYSCOMMAND(SC_MOVE | HTCAPTION)`.
        unsafe {
            // GetAsyncKeyState reports physical button state. Respect the
            // primary-button mapping to avoid entering keyboard-move mode.
            let primary = if GetSystemMetrics(SM_SWAPBUTTON) == 0 {
                VK_LBUTTON
            } else {
                VK_RBUTTON
            };
            if (GetAsyncKeyState(i32::from(primary.0)) as u16 & 0x8000) == 0 {
                return;
            }
            let _ = ReleaseCapture();
            let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(0xF012), LPARAM(0));
        }
    }
}

fn mark_taskbar_fullscreen(hwnd: HWND, fullscreen: bool) {
    // SAFETY: Runs on GPUI's STA main thread where COM is initialized; `hwnd` is a live window.
    unsafe {
        let Ok(taskbar): WinResult<ITaskbarList2> =
            CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        else {
            return;
        };
        let _ = taskbar.HrInit();
        let _ = taskbar.MarkFullscreenWindow(hwnd, fullscreen);
    }
}

pub(crate) fn toggle_maximize(window: &gpui::Window) {
    if window.is_fullscreen() {
        if let Some(h) = hwnd(window) {
            subclass::set_restore_maximized(h, false);
            // SAFETY: `h` is a live main-thread window borrowed from `window`.
            if unsafe { IsWindowVisible(h).as_bool() } {
                subclass::begin_fullscreen_exit(h);
            }
        }
        window.toggle_fullscreen();
        return;
    }
    if let Some(hwnd) = hwnd(window) {
        // SAFETY: `hwnd` is the UI thread's live top-level window shared by media and chrome.
        unsafe {
            let cmd = if IsZoomed(hwnd).as_bool() || window.is_maximized() {
                SW_RESTORE
            } else {
                SW_MAXIMIZE
            };
            let _ = ShowWindow(hwnd, cmd);
        }
    }
}

pub(crate) fn toggle_fullscreen(window: &gpui::Window, _always_on_top: bool) {
    let entering = !window.is_fullscreen();
    if let Some(hwnd) = hwnd(window) {
        if entering
            // SAFETY: `hwnd` is a live window owned by this UI thread.
            && unsafe { IsZoomed(hwnd).as_bool() }
        {
            subclass::set_restore_maximized(hwnd, true);
            // SAFETY: Restores the maximized window before GPUI transitions to borderless fullscreen.
            unsafe {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        }
        // `gpui_platform_windows 0.3.0`'s `toggle_fullscreen` runs asynchronously on its
        // foreground executor when the window is visible, so arm the target fullscreen state
        // here without overwriting it with the still-pre-transition `window.is_fullscreen()`.
        // SAFETY: `hwnd` is a live main-thread window borrowed from `window`.
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            if entering {
                subclass::begin_fullscreen_enter(hwnd);
            } else {
                subclass::begin_fullscreen_exit(hwnd);
            }
        }
    }
    window.toggle_fullscreen();
}

/// Enters borderless fullscreen directly on `display_id` while keeping GPUI's saved
/// `StyleAndBounds`, Win32's pre-fullscreen restore rect/DPI, and pre-fullscreen maximized state
/// anchored on the window's original display (#324).
pub(crate) fn enter_fullscreen_on_display(
    window: &gpui::Window,
    display_id: DisplayId,
    _always_on_top: bool,
) -> bool {
    let Some(hwnd) = hwnd(window) else {
        return false;
    };
    let monitor = HMONITOR(u64::from(display_id) as *mut _);
    if monitor.is_invalid() {
        return false;
    }
    let mut probe = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `hwnd` is a live main-thread window borrowed from `window`; `probe` is stack storage.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || !GetMonitorInfoW(monitor, &mut probe).as_bool()
        {
            return false;
        }
    }
    // If an enter-fullscreen transition is already in flight (before GPUI's async
    // `toggle_fullscreen` task runs), retarget its destination monitor without toggling a
    // second time (which would immediately bounce back out of fullscreen).
    if subclass::is_fullscreen(hwnd) == Some(true) {
        subclass::set_pending_fullscreen_monitor(hwnd, Some(monitor));
        return true;
    }
    // Restore maximized state on the original display first so GPUI captures the original
    // monitor's normal restore rect while `restore_maximized` re-maximizes on exit.
    // SAFETY: `hwnd` is a live main-thread window borrowed from `window`.
    if unsafe { IsZoomed(hwnd).as_bool() } {
        subclass::set_restore_maximized(hwnd, true);
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    subclass::begin_fullscreen_enter_on_monitor(hwnd, Some(monitor));
    window.toggle_fullscreen();
    true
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

/// Computes the full-monitor physical rect for a borderless fullscreen presentation on `mon`.
fn fullscreen_monitor_rect(mon: RECT) -> (i32, i32, i32, i32) {
    (
        mon.left,
        mon.top,
        (mon.right - mon.left).max(1),
        (mon.bottom - mon.top).max(1),
    )
}

/// Prepares a main-thread closure that moves a window onto a specific Windows display.
///
/// Must execute outside GPUI's `App`/`Window` borrow (on `foreground_executor`) because
/// `SetWindowPos` synchronously delivers `WM_MOVE`, `WM_SIZE`, and `WM_DPICHANGED`; calling it
/// inside an action handler fails GPUI's `app.try_borrow_mut()` in `on_resize`/`on_moved`,
/// dropping `Window::bounds_changed` and leaving `viewport_size`/`scale_factor` stuck on the
/// previous monitor while the D3D11 swapchain resizes to the new monitor.
pub(crate) fn prepare_move_window_to_display(
    window: &gpui::Window,
    display_id: DisplayId,
    always_on_top: bool,
) -> Option<Box<dyn FnOnce() -> bool>> {
    let hwnd = hwnd(window)?;
    let monitor = HMONITOR(u64::from(display_id) as *mut _);
    if monitor.is_invalid() {
        return None;
    }
    let mut probe = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `GetMonitorInfoW` validates `monitor` and fills stack-allocated `MONITORINFO`.
    if !unsafe { GetMonitorInfoW(monitor, &mut probe).as_bool() } {
        return None;
    }
    let handle = hwnd.0 as isize;
    let monitor_raw = monitor.0 as isize;
    let was_fullscreen = window.is_fullscreen();
    // SAFETY: Runs on the UI thread owning `hwnd`, outside GPUI's `App`/`Window` borrow; checks
    // `IsWindow` and re-queries live `MONITORINFO` before repositioning.
    Some(Box::new(move || unsafe {
        let hwnd = HWND(handle as *mut _);
        let monitor = HMONITOR(monitor_raw as *mut _);
        if !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return false;
        }
        let fullscreen = subclass::is_fullscreen(hwnd).unwrap_or(was_fullscreen);
        let visible = IsWindowVisible(hwnd).as_bool();
        if fullscreen {
            let (x, y, w, h) = fullscreen_monitor_rect(mi.rcMonitor);
            let after = if always_on_top {
                HWND_TOPMOST
            } else {
                HWND_TOP
            };
            // Omit `SWP_SHOWWINDOW` when already visible so `begin_window_resize` keeps its
            // DWM synchronization before changing physical bounds.
            let mut flags = SWP_NOACTIVATE | SWP_FRAMECHANGED;
            if !visible {
                flags |= SWP_SHOWWINDOW;
            }
            let ok = SetWindowPos(hwnd, Some(after), x, y, w, h, flags).is_ok();
            if ok {
                mark_taskbar_fullscreen(hwnd, true);
            }
            return ok;
        }
        // Already windowed/maximized on the requested display: preserve exact restore bounds
        // and maximized flag instead of unmaximizing and recentering before entering fullscreen.
        if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == monitor {
            return true;
        }
        if IsZoomed(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let mut current = RECT::default();
        if GetWindowRect(hwnd, &mut current).is_err() {
            return false;
        }
        let (x, y, w, h) = centered_window_rect_on_work_area(current, mi.rcWork);
        let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        if !visible {
            flags |= SWP_SHOWWINDOW;
        }
        SetWindowPos(hwnd, None, x, y, w, h, flags).is_ok()
    }))
}

pub(crate) fn exit_fullscreen_unmaximized(window: &gpui::Window) {
    if !window.is_fullscreen() {
        return;
    }
    if let Some(h) = hwnd(window) {
        subclass::set_restore_maximized(h, false);
        // SAFETY: `h` is a live main-thread window borrowed from `window`.
        if unsafe { IsWindowVisible(h).as_bool() } {
            subclass::begin_fullscreen_exit(h);
        }
    }
    window.toggle_fullscreen();
}

/// Prepares a main-thread closure that unmaximizes (if needed) and moves/resizes the Win32
/// window so its logical client area matches `(x, y, w, h)`. Run outside GPUI's `App`/`Window`
/// borrow on `foreground_executor` so synchronous `WM_SIZE`/`WM_MOVE` callbacks never re-enter GPUI.
pub(crate) fn prepare_set_window_bounds(
    window: &gpui::Window,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Option<Box<dyn FnOnce()>> {
    if !valid_window_bounds_request(window.is_fullscreen(), x, y, w, h) {
        return None;
    }
    let handle = hwnd(window)?.0 as isize;
    let fallback_scale = window.scale_factor().max(0.5);
    // SAFETY: Runs on the UI thread owning `hwnd`; checks `IsWindow` before touching the handle
    // and only uses stack-allocated out-parameters.
    Some(Box::new(move || unsafe {
        let hwnd = HWND(handle as *mut _);
        if !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() {
            return;
        }
        if subclass::is_fullscreen_or_live_resize(hwnd) {
            return;
        }
        if IsZoomed(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let mut win_rc = RECT::default();
        let mut cli_rc = RECT::default();
        let mut cli_origin = POINT { x: 0, y: 0 };
        if GetWindowRect(hwnd, &mut win_rc).is_err()
            || GetClientRect(hwnd, &mut cli_rc).is_err()
            || !ClientToScreen(hwnd, &mut cli_origin).as_bool()
        {
            return;
        }
        // The bounds task can run after the window crossed to a monitor with a
        // different DPI. Resolve the scale at execution time so the outer-frame
        // conversion uses the same physical scale as the current client rect.
        let scale = match GetDpiForWindow(hwnd) {
            0 => fallback_scale,
            dpi => (dpi as f32 / 96.0).max(0.5),
        };
        let (wx, wy, ww, wh) = win32_outer_rect_for_client(
            (x, y, w, h),
            scale,
            (win_rc.left, win_rc.top, win_rc.right, win_rc.bottom),
            (cli_rc.left, cli_rc.top, cli_rc.right, cli_rc.bottom),
            (cli_origin.x, cli_origin.y),
        );
        let _ = SetWindowPos(hwnd, None, wx, wy, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
    }))
}

pub(crate) fn sync_fullscreen_shell(window: &gpui::Window, fullscreen: bool, always_on_top: bool) {
    let Some(hwnd) = hwnd(window) else { return };
    let restore_maximized = subclass::update_fullscreen_state(hwnd, fullscreen);
    if fullscreen {
        // SAFETY: `hwnd` is a live main-thread window; strips stale `WS_MAXIMIZE` before sizing.
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE);
            if (style & WS_MAXIMIZE.0 as i32) != 0 {
                let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !(WS_MAXIMIZE.0 as i32));
            }
        }
        mark_taskbar_fullscreen(hwnd, true);
        // SAFETY: `hwnd` is a live main-thread window; `MONITORINFO` is stack-allocated with `cbSize`.
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !monitor.is_invalid() {
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                    let mon = mi.rcMonitor;
                    let after = if always_on_top {
                        HWND_TOPMOST
                    } else {
                        HWND_TOP
                    };
                    let mut current = RECT::default();
                    let already_matches = GetWindowRect(hwnd, &mut current).is_ok()
                        && current.left == mon.left
                        && current.top == mon.top
                        && current.right == mon.right
                        && current.bottom == mon.bottom;
                    let flags = if already_matches {
                        SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_SHOWWINDOW
                    } else {
                        SWP_FRAMECHANGED | SWP_SHOWWINDOW
                    };
                    let _ = SetWindowPos(
                        hwnd,
                        Some(after),
                        mon.left,
                        mon.top,
                        mon.right - mon.left,
                        mon.bottom - mon.top,
                        flags,
                    );
                }
            }
        }
    } else {
        mark_taskbar_fullscreen(hwnd, false);
        set_always_on_top(window, always_on_top);
        if restore_maximized {
            // `sync_fullscreen_shell` runs inside GPUI's `observe_window_bounds` borrow; use
            // `ShowWindowAsync` so `WM_SIZE` never re-enters GPUI synchronously.
            // SAFETY: `hwnd` is a live main-thread window returning to its pre-fullscreen maximized state.
            unsafe {
                let _ = ShowWindowAsync(hwnd, SW_MAXIMIZE);
            }
        }
    }
}

pub(crate) fn titlebar_double_click(window: &gpui::Window) {
    toggle_maximize(window);
}

/// Atomically cloaks the top-level Win32 window via DWM immediately before synchronous
/// video-surface and mpv teardown so the video frame and window chrome vanish together in
/// one composition frame instead of leaving a brief empty frame on screen (#312).
///
/// Uses `DWMWA_CLOAK` + `DwmFlush()` rather than `ShowWindow(SW_HIDE)` because cloaking
/// emits no synchronous `WM_ACTIVATE`/`WM_WINDOWPOSCHANGED` messages that could re-enter
/// GPUI callbacks while closing (`on_window_should_close` / `close_window`).
pub(crate) fn hide_window_for_close(window: &gpui::Window) {
    let Some(hwnd) = hwnd(window) else {
        return;
    };
    let cloak: u32 = 1;
    // SAFETY: `hwnd` is a live main-thread window borrowed from `window`; `cloak` is a 4-byte
    // Win32 `BOOL` (`TRUE`) whose exact byte size is passed to `DwmSetWindowAttribute`.
    unsafe {
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const cloak).cast(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
        {
            let _ = DwmFlush();
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::RECT;

    use super::{centered_window_rect_on_work_area, fullscreen_monitor_rect};

    #[test]
    fn fullscreen_monitor_rect_covers_primary_4k_and_negative_secondary_displays() {
        let display_1 = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let display_2 = RECT {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1600,
        };
        assert_eq!(fullscreen_monitor_rect(display_1), (0, 0, 3840, 2160));
        assert_eq!(fullscreen_monitor_rect(display_2), (-2560, 0, 2560, 1600));
    }

    #[test]
    fn centered_window_rect_clamps_oversized_4k_window_into_smaller_secondary_work_area() {
        let work_d1 = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2076,
        };
        let work_d2 = RECT {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1528,
        };
        let normal = RECT {
            left: 300,
            top: 200,
            right: 1580,
            bottom: 920,
        };
        assert_eq!(
            centered_window_rect_on_work_area(normal, work_d2),
            (-1920, 404, 1280, 720)
        );
        assert_eq!(
            centered_window_rect_on_work_area(normal, work_d1),
            (1280, 678, 1280, 720)
        );

        let oversized_4k = RECT {
            left: 100,
            top: 50,
            right: 3300,
            bottom: 1850,
        };
        assert_eq!(
            centered_window_rect_on_work_area(oversized_4k, work_d2),
            (-2560, 0, 2560, 1528)
        );
    }
}
