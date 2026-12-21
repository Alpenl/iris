//! Win32 HWND window-procedure subclass, live-resize/aspect-lock state,
//! touchscreen `GID_ZOOM` routing, and `WinVideoHost` lifecycle guard.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ScreenToClient,
    },
    UI::{
        Input::Touch::{
            CloseGestureInfoHandle, GESTUREINFO, GID_ZOOM, GetGestureInfo, HGESTUREINFO,
        },
        WindowsAndMessaging::*,
    },
};

use super::{GetDpiForWindow, GetSystemMetricsForDpi, appearance, hwnd};
use crate::platform::{TouchZoom, WindowAspectLock};

type ClientResize = Arc<dyn Fn((u32, u32), bool) + Send + Sync>;

struct WinWindowState {
    resize: ClientResize,
    prev_wndproc: WNDPROC,
    prev_wndproc_raw: isize,
    scale_factor: f64,
    is_fullscreen: bool,
    minimized: bool,
    restore_maximized: bool,
    live_resize: bool,
    aspect_lock: Option<WindowAspectLock>,
    touch_zoom: Option<TouchZoom>,
}

static WIN_WINDOW_STATES: LazyLock<Mutex<HashMap<isize, WinWindowState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn set_restore_maximized(hwnd: HWND, value: bool) {
    let key = hwnd.0 as isize;
    if let Some(st) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&key)
    {
        st.restore_maximized = value;
    }
}

pub(super) fn is_fullscreen_or_live_resize(hwnd: HWND) -> bool {
    let key = hwnd.0 as isize;
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .is_some_and(|st| st.is_fullscreen || st.live_resize)
}

/// Updates the subclass fullscreen flag synchronously before `window.toggle_fullscreen()`
/// so re-entrant `WM_GETMINMAXINFO` uses the target presentation without clamping to `rcWork`.
pub(super) fn set_fullscreen_hint(hwnd: HWND, fullscreen: bool) {
    let key = hwnd.0 as isize;
    if let Some(st) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&key)
    {
        st.is_fullscreen = fullscreen;
    }
}

pub(super) fn update_fullscreen_state(hwnd: HWND, fullscreen: bool) -> bool {
    let key = hwnd.0 as isize;
    let mut guard = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(st) = guard.get_mut(&key) {
        st.is_fullscreen = fullscreen;
        if fullscreen {
            false
        } else {
            std::mem::take(&mut st.restore_maximized)
        }
    } else {
        false
    }
}

fn fit_maximized_to_work_area(hwnd: HWND) {
    // SAFETY: Runs on the UI thread owning `hwnd`; stack `MONITORINFO` is sized with `cbSize`.
    unsafe {
        if (GetWindowLongW(hwnd, GWL_STYLE) & WS_THICKFRAME.0 as i32) == 0 {
            return;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid() {
            return;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return;
        }
        let dpi = match GetDpiForWindow(hwnd) {
            0 => 96,
            d => d,
        };
        let frame = GetSystemMetricsForDpi(SM_CXSIZEFRAME.0, dpi)
            + GetSystemMetricsForDpi(SM_CXPADDEDBORDER.0, dpi);
        let rc_work = mi.rcWork;
        let _ = SetWindowPos(
            hwnd,
            None,
            rc_work.left - frame,
            rc_work.top - frame,
            (rc_work.right - rc_work.left) + frame * 2,
            (rc_work.bottom - rc_work.top) + frame * 2,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

unsafe fn handle_wm_getminmaxinfo(hwnd: HWND, key: isize, lparam: LPARAM) {
    let is_fullscreen = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .is_some_and(|s| s.is_fullscreen);
    if is_fullscreen || lparam.0 == 0 {
        return;
    }
    // SAFETY: Caller invokes this from `WM_GETMINMAXINFO` on `hwnd`'s UI thread with a
    // non-null `lparam` pointing to Win32's writable `MINMAXINFO` struct.
    unsafe {
        if (GetWindowLongW(hwnd, GWL_STYLE) & WS_THICKFRAME.0 as i32) == 0 {
            return;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid() {
            return;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return;
        }
        let dpi = match GetDpiForWindow(hwnd) {
            0 => 96,
            d => d,
        };
        let frame = GetSystemMetricsForDpi(SM_CXSIZEFRAME.0, dpi)
            + GetSystemMetricsForDpi(SM_CXPADDEDBORDER.0, dpi);
        let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
        let rc_work = mi.rcWork;
        let rc_mon = mi.rcMonitor;
        mmi.ptMaxPosition.x = (rc_work.left - rc_mon.left) - frame;
        mmi.ptMaxPosition.y = (rc_work.top - rc_mon.top) - frame;
        mmi.ptMaxSize.x = (rc_work.right - rc_work.left) + frame * 2;
        mmi.ptMaxSize.y = (rc_work.bottom - rc_work.top) + frame * 2;
    }
}

unsafe fn handle_wm_sizing(hwnd: HWND, key: isize, wparam: WPARAM, lparam: LPARAM) -> bool {
    // SAFETY: Caller invokes this from `WM_SIZING` on `hwnd`'s UI thread; non-null `lparam`
    // points to Win32's writable drag-rect `RECT` for the duration of this message.
    unsafe {
        if lparam.0 == 0 || IsZoomed(hwnd).as_bool() {
            return false;
        }
        let Some(edge) = iris_app::ResizeEdge::from_win32_wmsz(wparam.0 as u32) else {
            return false;
        };
        let (is_fullscreen, lock, fallback_scale) = {
            let guard = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match guard.get(&key) {
                Some(st) => (st.is_fullscreen, st.aspect_lock, st.scale_factor),
                None => return false,
            }
        };
        let Some(lock) = lock else {
            return false;
        };
        if is_fullscreen || !lock.aspect.is_finite() || lock.aspect <= 0.0 {
            return false;
        }
        let mut win_rc = RECT::default();
        let mut cli_rc = RECT::default();
        if GetWindowRect(hwnd, &mut win_rc).is_err() || GetClientRect(hwnd, &mut cli_rc).is_err() {
            return false;
        }
        let nc_w = (win_rc.right - win_rc.left) - (cli_rc.right - cli_rc.left);
        let nc_h = (win_rc.bottom - win_rc.top) - (cli_rc.bottom - cli_rc.top);
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 {
            dpi as f32 / 96.0
        } else {
            fallback_scale as f32
        }
        .max(0.5);
        let chrome_w = lock.chrome_w.max(0.0);
        let chrome_h = lock.chrome_h.max(0.0);
        let chrome_px = (
            (chrome_w * scale).round() as i32,
            (chrome_h * scale).round() as i32,
        );
        let min_cli_w = iris_app::MIN_WINDOW_SIZE.0.max(if chrome_w > 0.5 {
            chrome_w + 220.0
        } else {
            0.0
        });
        let min_outer_px = (
            (min_cli_w * scale).round() as i32 + nc_w.max(0),
            (iris_app::MIN_WINDOW_SIZE.1 * scale).round() as i32 + nc_h.max(0),
        );
        let target = &mut *(lparam.0 as *mut RECT);
        let (left, top, right, bottom) = iris_app::constrain_aspect_resize_rect(
            (target.left, target.top, target.right, target.bottom),
            edge,
            lock.aspect,
            chrome_px,
            (nc_w, nc_h),
            min_outer_px,
        );
        target.left = left;
        target.top = top;
        target.right = right;
        target.bottom = bottom;
        true
    }
}

/// GPUI 0.3.0 Direct Manipulation registers `PT_TOUCHPAD` contacts only. Route `GID_ZOOM`
/// from a touchscreen to the same window's pinch handler outside the native callback.
pub(crate) fn touchscreen_pinches(
    window: &gpui::Window,
) -> Option<futures::channel::mpsc::Receiver<gpui::PinchEvent>> {
    let key = hwnd(window)?.0 as isize;
    let (tx, rx) = futures::channel::mpsc::channel(8);
    let mut states = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    states.get_mut(&key)?.touch_zoom = Some(TouchZoom { baseline: None, tx });
    Some(rx)
}

fn handle_touch_zoom(hwnd: HWND, lparam: LPARAM) -> bool {
    let handle = HGESTUREINFO(lparam.0 as *mut _);
    let mut info = GESTUREINFO {
        cbSize: std::mem::size_of::<GESTUREINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `WM_GESTURE` carries a valid `HGESTUREINFO` until consumed or forwarded.
    // Only close handles we consume. The previous procedure owns all other messages.
    if unsafe { GetGestureInfo(handle, &mut info) }.is_err() || info.dwID != GID_ZOOM.0 {
        return false;
    }
    let mut point = POINT {
        x: info.ptsLocation.x.into(),
        y: info.ptsLocation.y.into(),
    };
    // SAFETY: `hwnd` is the live subclassed window and `&mut point` is valid stack storage.
    if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
        return false;
    }
    // SAFETY: `hwnd` is a live window handle on this UI thread.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let phase = if info.dwFlags & GF_END != 0 {
        gpui::TouchPhase::Ended
    } else if info.dwFlags & GF_BEGIN != 0 {
        gpui::TouchPhase::Started
    } else {
        gpui::TouchPhase::Moved
    };
    {
        let mut states = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(state) = states.get_mut(&(hwnd.0 as isize)) else {
            return false;
        };
        let Some(zoom) = &mut state.touch_zoom else {
            return false;
        };
        let scale = if dpi == 0 {
            state.scale_factor as f32
        } else {
            dpi as f32 / 96.
        };
        let position = gpui::point(
            gpui::px(point.x as f32 / scale),
            gpui::px(point.y as f32 / scale),
        );
        zoom.sample(info.dwSequenceID, info.ullArguments as u32, phase, position);
    }
    // SAFETY: We consumed this `WM_GESTURE` (`GID_ZOOM`) message, so Win32 requires closing `handle` once.
    let _ = unsafe { CloseGestureInfoHandle(handle) };
    true
}

/// An isolated resize can land just before DWM composes its first animation
/// frame, clipping the old buffer to the new client. Finish the old frame
/// before changing bounds. The native sizing loop already paces drag events.
fn begin_window_resize(hwnd: HWND, pos: &WINDOWPOS) {
    if (pos.flags & (SWP_NOSIZE | SWP_SHOWWINDOW | SWP_HIDEWINDOW)).0 != 0
        || pos.cx <= 0
        || pos.cy <= 0
        || WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(hwnd.0 as isize))
            .is_none_or(|state| state.live_resize)
    {
        return;
    }
    // SAFETY: The UI thread owns this HWND. No window or layout lock is
    // held while waiting for the compositor. Pure moves never wait.
    unsafe {
        let mut rect = RECT::default();
        if !IsIconic(hwnd).as_bool()
            && IsWindowVisible(hwnd).as_bool()
            && GetWindowRect(hwnd, &mut rect).is_ok()
            && (pos.cx, pos.cy) != (rect.right - rect.left, rect.bottom - rect.top)
            && let Err(error) = windows::Win32::Graphics::Dwm::DwmFlush()
        {
            log::debug!("could not synchronize window resize with DWM: {error}");
        }
    }
}

unsafe extern "system" fn window_subclass_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let key = hwnd.0 as isize;
    let prev = {
        let guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.get(&key).and_then(|s| s.prev_wndproc)
    };
    match msg {
        WM_GESTURE
            if catch_unwind(AssertUnwindSafe(|| handle_touch_zoom(hwnd, lparam)))
                .unwrap_or(false) =>
        {
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            // SAFETY: `WM_GETMINMAXINFO` supplies a valid `MINMAXINFO*` in `lparam` when non-zero; panics are caught.
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                handle_wm_getminmaxinfo(hwnd, key, lparam);
            }));
            res
        }
        WM_WINDOWPOSCHANGING if lparam.0 != 0 => {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: Copy the message's `WINDOWPOS` before any re-entry.
                let pos = unsafe { *(lparam.0 as *const WINDOWPOS) };
                begin_window_resize(hwnd, &pos);
            }));
            // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        WM_SIZE => {
            // Track iconic transitions so the render worker can sleep while
            // minimized and wake immediately on restore even at identical size.
            let is_minimized = wparam.0 == SIZE_MINIMIZED as usize;
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let notify = {
                    let mut guard = WIN_WINDOW_STATES
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    guard.get_mut(&key).and_then(|state| {
                        let was_minimized = std::mem::replace(&mut state.minimized, is_minimized);
                        (!is_minimized).then(|| (state.resize.clone(), was_minimized))
                    })
                };
                if let Some((resize, restored)) = notify {
                    let size = lparam.0 as u32;
                    resize((size & 0xffff, size >> 16), restored);
                }
            }));
            // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        WM_SIZING => {
            // Mark the native live-resize gesture before evaluating the aspect
            // lock. Fit-to-video reads this flag on the next GPUI frame and
            // leaves the user's intermediate geometry untouched.
            if let Some(state) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&key)
            {
                state.live_resize = true;
            }
            // SAFETY: `WM_SIZING` supplies a writable `RECT*` in `lparam` when non-zero; panics are caught.
            let handled = catch_unwind(AssertUnwindSafe(|| unsafe {
                handle_wm_sizing(hwnd, key, wparam, lparam)
            }))
            .unwrap_or(false);
            if handled {
                LRESULT(1)
            } else {
                // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
                unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
            }
        }
        WM_EXITSIZEMOVE => {
            // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            if let Some(state) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&key)
            {
                state.live_resize = false;
            }
            res
        }
        WM_NCDESTROY => {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let removed = WIN_WINDOW_STATES
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
                if let Some(st) = removed {
                    // SAFETY: `hwnd` is being destroyed on its UI thread; restore the original
                    // `WNDPROC` only if our subclass procedure is still at the head of the chain.
                    unsafe {
                        if GetWindowLongPtrW(hwnd, GWLP_WNDPROC)
                            == window_subclass_wndproc as *const () as isize
                        {
                            let _ = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, st.prev_wndproc_raw);
                        }
                    }
                }
            }));
            // SAFETY: Forwards `WM_NCDESTROY` to the previous `WNDPROC` to complete window teardown.
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        // SAFETY: Forwards unhandled messages to the previous `WNDPROC` recorded during subclassing.
        _ => unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) },
    }
}

fn install_window_subclass(
    resize: ClientResize,
    top_hwnd: HWND,
    scale_factor: f64,
    is_fullscreen: bool,
) -> anyhow::Result<()> {
    let key = top_hwnd.0 as isize;
    {
        let guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        anyhow::ensure!(!guard.contains_key(&key), "video host already registered");
    }
    // SAFETY: Runs on the UI thread owning `top_hwnd`; restored on `WM_NCDESTROY`.
    let prev_raw = unsafe {
        SetWindowLongPtrW(
            top_hwnd,
            GWLP_WNDPROC,
            window_subclass_wndproc as *const () as isize,
        )
    };
    if prev_raw == 0 {
        anyhow::bail!(
            "installing video host window procedure: {}",
            std::io::Error::last_os_error()
        );
    }
    // SAFETY: `SetWindowLongPtrW(GWLP_WNDPROC)` returned the non-null previous Win32 `WNDPROC`
    // function pointer (same ABI width as `isize` / `WNDPROC`).
    let prev_wndproc = unsafe { std::mem::transmute::<isize, WNDPROC>(prev_raw) };
    // SAFETY: `top_hwnd` is a valid live window handle owned by this UI thread.
    let minimized = unsafe { IsIconic(top_hwnd).as_bool() };
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            key,
            WinWindowState {
                resize,
                prev_wndproc,
                prev_wndproc_raw: prev_raw,
                scale_factor,
                is_fullscreen,
                minimized,
                restore_maximized: false,
                live_resize: false,
                aspect_lock: None,
                touch_zoom: None,
            },
        );
    // SAFETY: `top_hwnd` is a valid live window handle owned by this UI thread.
    if !is_fullscreen && unsafe { IsZoomed(top_hwnd).as_bool() } {
        fit_maximized_to_work_area(top_hwnd);
    }
    Ok(())
}

fn uninstall_window_subclass(top_hwnd: HWND) {
    let key = top_hwnd.0 as isize;
    let Some(state) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&key)
    else {
        return;
    };
    // SAFETY: The subclass was installed on this HWND by `install_window_subclass`.
    // Restore it only while the HWND still points at our procedure. The guard also
    // makes this safe when teardown follows `WM_NCDESTROY`, which already removed it.
    unsafe {
        if IsWindow(Some(top_hwnd)).as_bool()
            && GetWindowLongPtrW(top_hwnd, GWLP_WNDPROC)
                == window_subclass_wndproc as *const () as isize
        {
            let _ = SetWindowLongPtrW(top_hwnd, GWLP_WNDPROC, state.prev_wndproc_raw);
        }
    }
}

/// Owns the input and sizing subclass for the lifetime of a media surface.
/// Both DirectComposition targets belong to the GPUI window.
pub(crate) struct WinVideoHost(HWND);

impl WinVideoHost {
    pub(crate) fn attach(
        window: &gpui::Window,
        resize: impl Fn((u32, u32), bool) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let host = hwnd(window).ok_or_else(|| anyhow::anyhow!("missing Win32 HWND"))?;
        appearance::disable_window_composition_accent(host);
        install_window_subclass(
            Arc::new(resize),
            host,
            f64::from(window.scale_factor()).max(1.0),
            window.is_fullscreen(),
        )?;
        Ok(Self(host))
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.0
    }
}

impl Drop for WinVideoHost {
    fn drop(&mut self) {
        uninstall_window_subclass(self.0);
    }
}

/// Returns whether the native window is in a live edge-resize gesture.
pub(crate) fn is_window_resizing(window: &gpui::Window) -> bool {
    hwnd(window).is_some_and(|hwnd| {
        WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(hwnd.0 as isize))
            .is_some_and(|state| state.live_resize)
    })
}

/// Updates the `WM_SIZING` aspect-ratio lock on the subclassed main HWND.
pub(crate) fn sync_window_aspect_lock(window: &gpui::Window, lock: Option<WindowAspectLock>) {
    let Some(hwnd) = hwnd(window) else { return };
    let key = hwnd.0 as isize;
    if let Some(st) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&key)
    {
        st.aspect_lock = if window.is_fullscreen() { None } else { lock };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use windows::Win32::Foundation::HWND;

    #[test]
    fn invalid_video_host_cannot_register_a_subclass() {
        let missing = HWND::default();
        assert!(
            super::install_window_subclass(Arc::new(|_, _| unreachable!()), missing, 1., false)
                .is_err()
        );
        assert!(!super::WIN_WINDOW_STATES.lock().unwrap().contains_key(&0));
    }
}
