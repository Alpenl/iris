//! Win32 window state operations: cursor visibility, hover hit-testing, always-on-top,
//! display sleep prevention, drag move, maximize/fullscreen transitions, and display moves.

use std::sync::atomic::AtomicUsize;

use gpui::DisplayId;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
        MonitorFromWindow,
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
            subclass::set_fullscreen_hint(h, false);
        }
        window.toggle_fullscreen();
        if let Some(h) = hwnd(window) {
            subclass::set_fullscreen_hint(h, window.is_fullscreen());
        }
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
        subclass::set_fullscreen_hint(hwnd, entering);
    }
    window.toggle_fullscreen();
    if let Some(hwnd) = hwnd(window) {
        subclass::set_fullscreen_hint(hwnd, window.is_fullscreen());
    }
}

/// Moves a window to a specific Windows display. Iris fullscreen is a borderless
/// native rectangle rather than a separate OS mode, so moving the HWND is enough
/// to move an already-fullscreen window and keeps the GPUI fullscreen state intact.
/// For a windowed presentation, preserve the outer frame size and center it on
/// the requested display. The caller enters fullscreen after this move.
pub(crate) fn move_window_to_display(window: &gpui::Window, display_id: DisplayId) -> bool {
    let Some(hwnd) = hwnd(window) else {
        return false;
    };
    let monitor = HMONITOR(u64::from(display_id) as *mut _);
    if monitor.is_invalid() {
        return false;
    }
    // SAFETY: `hwnd` is a live main-thread window; `GetMonitorInfoW` validates `monitor` and
    // fills stack-allocated `MONITORINFO` initialized with `cbSize`.
    unsafe {
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return false;
        }
        let fullscreen = window.is_fullscreen();
        let (x, y, w, h) = if fullscreen {
            let rect = mi.rcMonitor;
            (
                rect.left,
                rect.top,
                (rect.right - rect.left).max(1),
                (rect.bottom - rect.top).max(1),
            )
        } else {
            if IsZoomed(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let mut current = RECT::default();
            if GetWindowRect(hwnd, &mut current).is_err() {
                return false;
            }
            let w = (current.right - current.left).max(1);
            let h = (current.bottom - current.top).max(1);
            let work = mi.rcWork;
            let x = work.left + ((work.right - work.left - w) / 2).max(0);
            let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
            (x, y, w, h)
        };
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
        )
        .is_ok()
    }
}

pub(crate) fn exit_fullscreen_unmaximized(window: &gpui::Window) {
    if !window.is_fullscreen() {
        return;
    }
    if let Some(h) = hwnd(window) {
        subclass::set_restore_maximized(h, false);
        subclass::set_fullscreen_hint(h, false);
    }
    window.toggle_fullscreen();
    if let Some(h) = hwnd(window) {
        subclass::set_fullscreen_hint(h, window.is_fullscreen());
    }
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
                    let _ = SetWindowPos(
                        hwnd,
                        Some(after),
                        mon.left,
                        mon.top,
                        mon.right - mon.left,
                        mon.bottom - mon.top,
                        SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                    );
                }
            }
        }
    } else {
        mark_taskbar_fullscreen(hwnd, false);
        set_always_on_top(window, always_on_top);
        if restore_maximized {
            // SAFETY: `hwnd` is a live main-thread window returning to its pre-fullscreen maximized state.
            unsafe {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
        }
    }
}

pub(crate) fn titlebar_double_click(window: &gpui::Window) {
    toggle_maximize(window);
}
