use super::{Apply, Failure};
use gpui::{Bounds, DisplayId, Pixels, Window, px};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, MONITORINFO},
    UI::Input::KeyboardAndMouse::ReleaseCapture,
    UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetClientRect, GetWindowLongW, GetWindowRect, HTCAPTION, HWND_NOTOPMOST,
        HWND_TOP, HWND_TOPMOST, IsIconic, IsWindow, PostMessageW, SC_MOVE, SW_HIDE,
        SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
        SetWindowPos, ShowWindow, WM_SYSCOMMAND, WS_EX_TOPMOST,
    },
};

pub(super) type Handle = HWND;

pub(super) fn handle(window: &Window) -> Result<Handle, Failure> {
    let handle = HasWindowHandle::window_handle(window).map_err(|_| Failure::AdjustmentFailed)?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(Failure::AdjustmentFailed);
    };
    Ok(handle.hwnd.get() as HWND)
}

/// Measure the current DPI's nonclient frame instead of assuming equal top
/// and bottom borders. Iris draws its own title bar inside the client area.
fn borders(hwnd: HWND) -> Option<RECT> {
    let mut outer = RECT::default();
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: The handle belongs to the live GPUI window on this thread.
    // All output pointers are stack values of the required Win32 type.
    unsafe {
        if IsIconic(hwnd) != 0
            || GetWindowRect(hwnd, &mut outer) == 0
            || GetClientRect(hwnd, &mut client) == 0
            || ClientToScreen(hwnd, &mut origin) == 0
        {
            return None;
        }
    }
    Some(RECT {
        left: (origin.x - outer.left).max(0),
        top: (origin.y - outer.top).max(0),
        right: (outer.right - origin.x - client.right).max(0),
        bottom: (outer.bottom - origin.y - client.bottom).max(0),
    })
}

pub(super) fn workspace(window: &Window, mut work: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    if window.is_fullscreen() || window.is_maximized() {
        return None;
    }
    let b = borders(handle(window).ok()?)?;
    let dpi = window.scale_factor();
    work.origin.x += px(b.left as f32 / dpi);
    work.origin.y += px(b.top as f32 / dpi);
    work.size.width -= px((b.left + b.right) as f32 / dpi);
    work.size.height -= px((b.top + b.bottom) as f32 / dpi);
    Some(work)
}

pub(super) fn drag(window: &Window) {
    // SC_MOVE with the caption hit code starts the system's own move loop.
    const DRAG_MOVE: usize = SC_MOVE as usize | HTCAPTION as usize;
    let Ok(hwnd) = handle(window) else {
        return;
    };
    // SAFETY: The live GPUI window belongs to this thread. The message is
    // posted, so the modal loop starts after GPUI has released its borrow.
    unsafe {
        ReleaseCapture();
        PostMessageW(hwnd, WM_SYSCOMMAND, DRAG_MOVE, 0);
    }
}

fn place(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) -> Apply {
    Box::new(move || {
        // SAFETY: Called immediately after GPUI releases its borrow. Never
        // queue an HWND for later use. Do not change Z-order or activation.
        let ok = unsafe {
            IsWindow(hwnd) != 0
                && IsIconic(hwnd) == 0
                && SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                ) != 0
        };
        if ok {
            Ok(())
        } else {
            Err(Failure::AdjustmentFailed)
        }
    })
}

pub(super) fn prepare(window: &Window, bounds: Bounds<Pixels>) -> Result<Apply, Failure> {
    let hwnd = handle(window)?;
    let b = borders(hwnd).ok_or(Failure::AdjustmentFailed)?;
    let physical = |p: Pixels| (f32::from(p) * window.scale_factor()).round() as i32;
    Ok(place(
        hwnd,
        physical(bounds.origin.x)
            .checked_sub(b.left)
            .ok_or(Failure::AdjustmentFailed)?,
        physical(bounds.origin.y)
            .checked_sub(b.top)
            .ok_or(Failure::AdjustmentFailed)?,
        physical(bounds.size.width)
            .checked_add(b.left + b.right)
            .ok_or(Failure::AdjustmentFailed)?,
        physical(bounds.size.height)
            .checked_add(b.top + b.bottom)
            .ok_or(Failure::AdjustmentFailed)?,
    ))
}

pub(super) fn present(window: &Window, display: DisplayId) -> Result<Apply, Failure> {
    let hwnd = handle(window)?;
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: GPUI 0.3 WindowsDisplay uses the HMONITOR as DisplayId. This
    // comes from a fresh display enumeration, never from stored layout data.
    if unsafe { GetMonitorInfoW(u64::from(display) as _, &mut info) } == 0 {
        return Err(Failure::Disconnected);
    }
    let r = info.rcMonitor;
    Ok(place(
        hwnd,
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top,
    ))
}

pub(super) fn minimized(hwnd: Handle) -> bool {
    // SAFETY: Querying a stale handle only answers FALSE.
    unsafe { IsIconic(hwnd) != 0 }
}

pub(super) fn behind(hwnd: Handle, front: Handle) {
    // SAFETY: Runs on the thread that owns both windows, outside of a GPUI
    // borrow. Neither activation nor geometry changes.
    unsafe {
        if IsWindow(hwnd) == 0 || IsWindow(front) == 0 {
            return;
        }
        // A pinned player is in a band of its own, which notes do not join.
        let pinned = GetWindowLongW(front, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
        SetWindowPos(
            hwnd,
            if pinned { HWND_TOP } else { front },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

pub(super) fn show(hwnd: Handle, visible: bool) {
    let command = if visible { SW_SHOWNOACTIVATE } else { SW_HIDE };
    // SAFETY: Runs on the owning thread, outside of a GPUI borrow. A stale
    // handle is refused by the system.
    unsafe {
        if IsWindow(hwnd) != 0 {
            ShowWindow(hwnd, command);
        }
    }
}

pub(super) fn pin(window: &Window, previous: Option<isize>) -> Result<Option<isize>, Failure> {
    let hwnd = handle(window)?;
    // SAFETY: This window is live and owned by this thread. Only change
    // the topmost band. Keep focus, geometry and any previous pin intact.
    unsafe {
        let pinned = || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
        let old = pinned();
        let on = previous.is_none_or(|p| p != 0);
        let band = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        if SetWindowPos(
            hwnd,
            band,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        ) == 0
            || pinned() != on
        {
            return Err(Failure::AdjustmentFailed);
        }
        Ok(previous.is_none().then_some(old as isize))
    }
}
