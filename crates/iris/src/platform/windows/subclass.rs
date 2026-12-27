//! Win32 HWND window-procedure subclass, live-resize/aspect-lock state,
//! touchscreen `GID_ZOOM` routing, and `WinVideoHost` lifecycle guard.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::{
            ClientToScreen, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST,
            MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, MonitorFromRect,
            MonitorFromWindow, ScreenToClient,
        },
    },
    UI::{
        Input::{
            KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT},
            Touch::{CloseGestureInfoHandle, GESTUREINFO, GID_ZOOM, GetGestureInfo, HGESTUREINFO},
        },
        WindowsAndMessaging::*,
    },
};

use super::{GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, appearance, hwnd};
use crate::platform::{TouchZoom, WindowAspectLock};

type ClientResize = Arc<dyn Fn((u32, u32), bool) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq)]
struct FullscreenRestoreRect {
    rect: RECT,
    dpi: u32,
}

struct WinWindowState {
    resize: ClientResize,
    prev_wndproc: WNDPROC,
    prev_wndproc_raw: isize,
    scale_factor: f64,
    last_monitor: isize,
    move_msg_gen: u64,
    size_msg_gen: u64,
    in_dpi_changed: bool,
    in_fullscreen_monitor_snap: bool,
    is_fullscreen: bool,
    minimized: bool,
    restore_maximized: bool,
    live_resize: bool,
    pending_fullscreen_monitor: Option<isize>,
    fullscreen_restore_rect: Option<FullscreenRestoreRect>,
    exiting_fullscreen_restore: Option<FullscreenRestoreRect>,
    aspect_lock: Option<WindowAspectLock>,
    touch_zoom: Option<TouchZoom>,
    move_grab: Option<MoveGrab>,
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

pub(super) fn is_fullscreen(hwnd: HWND) -> Option<bool> {
    let key = hwnd.0 as isize;
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .map(|st| st.is_fullscreen)
}

/// Arms fullscreen state synchronously before `window.toggle_fullscreen()` enters fullscreen,
/// capturing the pre-fullscreen outer rect and DPI so a later exit from a different-DPI monitor
/// does not double-scale GPUI's saved `StyleAndBounds` rect, and so `WM_GETMINMAXINFO` /
/// `WM_DPICHANGED` keep target monitor bounds without clamping to `rcWork`.
pub(super) fn begin_fullscreen_enter(hwnd: HWND) {
    begin_fullscreen_enter_on_monitor(hwnd, None);
}

/// Variant of [`begin_fullscreen_enter`] that also redirects GPUI's borderless fullscreen
/// placement onto `target_monitor` in place during `WM_WINDOWPOSCHANGING`, leaving the window's
/// pre-fullscreen origin/bounds/maximized state untouched on its original monitor.
pub(super) fn begin_fullscreen_enter_on_monitor(hwnd: HWND, target_monitor: Option<HMONITOR>) {
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a live main-thread window; `rect` is writable stack storage.
    let saved = unsafe {
        if GetWindowRect(hwnd, &mut rect).is_ok()
            && rect.right > rect.left
            && rect.bottom > rect.top
        {
            Some(FullscreenRestoreRect {
                rect,
                dpi: GetDpiForWindow(hwnd),
            })
        } else {
            None
        }
    };
    let key = hwnd.0 as isize;
    if let Some(st) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&key)
    {
        st.is_fullscreen = true;
        st.pending_fullscreen_monitor = target_monitor.map(|m| m.0 as isize);
        st.fullscreen_restore_rect = saved;
        st.exiting_fullscreen_restore = None;
    }
}

/// Retargets an already-armed fullscreen entry transition onto `target_monitor` without
/// disturbing the captured pre-fullscreen restore geometry.
pub(super) fn set_pending_fullscreen_monitor(hwnd: HWND, target_monitor: Option<HMONITOR>) {
    let key = hwnd.0 as isize;
    if let Some(st) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&key)
        && st.is_fullscreen
    {
        st.pending_fullscreen_monitor = target_monitor.map(|m| m.0 as isize);
    }
}

/// Marks fullscreen exit synchronously before `window.toggle_fullscreen()` restores the window,
/// transferring the pre-fullscreen restore rect so any cross-DPI `WM_DPICHANGED` during restore
/// preserves the original physical dimensions instead of re-scaling them.
pub(super) fn begin_fullscreen_exit(hwnd: HWND) {
    let key = hwnd.0 as isize;
    if let Some(st) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&key)
    {
        st.is_fullscreen = false;
        st.pending_fullscreen_monitor = None;
        st.exiting_fullscreen_restore = st.fullscreen_restore_rect.take();
    }
}

/// WM_WINDOWPOSCHANGING is a proposal, not confirmation of final placement.
/// Keep the requested display through intermediate style and DPI messages, then
/// hand it to the shell for the one full-monitor placement at fullscreen sync.
pub(super) fn update_fullscreen_state(hwnd: HWND, fullscreen: bool) -> (bool, Option<HMONITOR>) {
    let key = hwnd.0 as isize;
    let mut guard = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(st) = guard.get_mut(&key) {
        st.is_fullscreen = fullscreen;
        let target = st.pending_fullscreen_monitor.take();
        if fullscreen {
            st.exiting_fullscreen_restore = None;
            (false, target.map(|raw| HMONITOR(raw as *mut _)))
        } else {
            st.fullscreen_restore_rect = None;
            // Preserve `exiting_fullscreen_restore` here: GPUI's `observe_window_bounds` calls
            // `sync_fullscreen_shell(false)` synchronously during the exit `SetWindowPos`'s
            // `WM_MOVE`/`WM_SIZE`, before Win32 delivers the trailing `WM_DPICHANGED`.
            // `handle_wm_dpichanged` verifies it against the live window rect and consumes it,
            // and `WM_ENTERSIZEMOVE`/`WM_SIZING` clear it on any subsequent user gesture.
            (std::mem::take(&mut st.restore_maximized), None)
        }
    } else {
        (false, None)
    }
}

fn rects_equal(a: RECT, b: RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MonitorCandidate {
    rect: RECT,
    dpi: Option<u32>,
}

pub(super) fn monitor_rect(monitor: HMONITOR) -> Option<RECT> {
    if monitor.is_invalid() {
        return None;
    }
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `mi` is stack-allocated and initialized with `cbSize`.
    unsafe { GetMonitorInfoW(monitor, &mut mi).as_bool() }.then_some(mi.rcMonitor)
}

fn monitor_work_rect(monitor: HMONITOR) -> Option<RECT> {
    if monitor.is_invalid() {
        return None;
    }
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `mi` is stack-allocated and initialized with `cbSize`.
    unsafe { GetMonitorInfoW(monitor, &mut mi).as_bool() }.then_some(mi.rcWork)
}

/// Determines whether a `WM_WINDOWPOSCHANGING` event is GPUI's borderless fullscreen entry
/// `SetWindowPos` that should land directly on `target_monitor_rect` in one atomic placement.
fn fullscreen_enter_windowpos_override(
    is_fullscreen: bool,
    flags: SET_WINDOW_POS_FLAGS,
    has_sysmenu_style: bool,
    target_monitor_rect: Option<RECT>,
) -> Option<RECT> {
    if !is_fullscreen
        || has_sysmenu_style
        || (flags & SWP_FRAMECHANGED).0 == 0
        || (flags & (SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW)).0 != 0
    {
        return None;
    }
    target_monitor_rect.filter(|rc| rc.right > rc.left && rc.bottom > rc.top)
}

/// If exiting fullscreen would restore onto a disconnected monitor (no overlapping live
/// display), centers and clamps the restored rect inside `nearest_work` so the window is
/// never stranded off-screen.
fn fullscreen_exit_offscreen_fallback(
    is_fullscreen: bool,
    has_exiting_restore: bool,
    flags: SET_WINDOW_POS_FLAGS,
    proposed: RECT,
    has_overlapping_monitor: bool,
    nearest_work: Option<RECT>,
) -> Option<RECT> {
    if is_fullscreen
        || !has_exiting_restore
        || has_overlapping_monitor
        || (flags & SWP_FRAMECHANGED).0 == 0
        || (flags & (SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW)).0 != 0
        || proposed.right <= proposed.left
        || proposed.bottom <= proposed.top
    {
        return None;
    }
    let work = nearest_work.filter(|rc| rc.right > rc.left && rc.bottom > rc.top)?;
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let w = (proposed.right - proposed.left).max(1).min(work_w);
    let h = (proposed.bottom - proposed.top).max(1).min(work_h);
    let left = work.left + ((work_w - w) / 2).max(0);
    let top = work.top + ((work_h - h) / 2).max(0);
    Some(RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    })
}

fn monitor_candidate(monitor: HMONITOR) -> Option<MonitorCandidate> {
    const MDT_EFFECTIVE_DPI: i32 = 0;
    let rect = monitor_rect(monitor)?;
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    // SAFETY: `monitor` was validated by `GetMonitorInfoW`; `dpi_x` and `dpi_y` are stack storage.
    let dpi = (unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
        >= 0
        && dpi_x > 0)
        .then_some(dpi_x);
    Some(MonitorCandidate { rect, dpi })
}

/// Resolves the destination monitor's `rcMonitor` during fullscreen `WM_DPICHANGED`, matching
/// against `new_dpi` so a scaled `suggested_rect` that spills >50% onto an adjacent larger
/// low-DPI monitor (e.g. 4K@100% -> 1080p@200%) cannot bounce the window back.
fn select_dpi_changed_monitor_rect(
    new_dpi: u32,
    window_monitor: Option<MonitorCandidate>,
    suggested_rect_monitor: Option<MonitorCandidate>,
    suggested_origin_monitor: Option<MonitorCandidate>,
) -> Option<RECT> {
    let matches_dpi = |candidate: Option<MonitorCandidate>| -> Option<RECT> {
        let candidate = candidate?;
        (new_dpi > 0 && candidate.dpi == Some(new_dpi)).then_some(candidate.rect)
    };
    matches_dpi(window_monitor)
        .or_else(|| matches_dpi(suggested_rect_monitor))
        .or_else(|| matches_dpi(suggested_origin_monitor))
        .or_else(|| suggested_rect_monitor.map(|c| c.rect))
        .or_else(|| suggested_origin_monitor.map(|c| c.rect))
        .or_else(|| window_monitor.map(|c| c.rect))
}

fn scale_restore_rect(rect: RECT, saved_dpi: u32, target_dpi: u32) -> RECT {
    if saved_dpi == 0 || target_dpi == 0 || saved_dpi == target_dpi {
        return rect;
    }
    let ratio = f64::from(target_dpi) / f64::from(saved_dpi);
    let w = (f64::from((rect.right - rect.left).max(1)) * ratio)
        .round()
        .max(1.0) as i32;
    let h = (f64::from((rect.bottom - rect.top).max(1)) * ratio)
        .round()
        .max(1.0) as i32;
    RECT {
        left: rect.left,
        top: rect.top,
        right: rect.left.saturating_add(w),
        bottom: rect.top.saturating_add(h),
    }
}

fn resolve_dpi_changed_rect(
    is_fullscreen: bool,
    is_iconic: bool,
    target_monitor_rect: Option<RECT>,
    exiting_restore: Option<FullscreenRestoreRect>,
    current_window_rect: Option<RECT>,
    new_dpi: u32,
) -> Option<RECT> {
    if is_iconic {
        return None;
    }
    if is_fullscreen {
        return target_monitor_rect;
    }
    exiting_restore
        .filter(|saved| current_window_rect.is_some_and(|current| rects_equal(current, saved.rect)))
        .map(|saved| scale_restore_rect(saved.rect, saved.dpi, new_dpi))
}

fn pack_signed_lparam(x: i32, y: i32) -> LPARAM {
    let lo = (x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16) as u16 as usize;
    let hi = (y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16) as u16 as usize;
    LPARAM(((hi << 16) | lo) as isize)
}

fn pack_unsigned_lparam(w: i32, h: i32) -> LPARAM {
    let lo = w.clamp(0, i32::from(u16::MAX)) as u16 as usize;
    let hi = h.clamp(0, i32::from(u16::MAX)) as u16 as usize;
    LPARAM(((hi << 16) | lo) as isize)
}

unsafe fn sync_monitor_change(hwnd: HWND, key: isize, prev: WNDPROC) -> Option<(HMONITOR, bool)> {
    // SAFETY: `hwnd` is a live window handle on its UI thread.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return None;
    }
    let raw = monitor.0 as isize;
    let changed = {
        let mut guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let state = guard.get_mut(&key)?;
        if state.last_monitor == raw {
            false
        } else {
            state.last_monitor = raw;
            true
        }
    };
    if changed {
        // `gpui_platform_windows 0.3.0`'s `handle_move_msg` only refreshes `state.display`
        // when the logical center (which can still use the old scale before `WM_DPICHANGED`)
        // leaves the previous monitor's logical bounds. Forwarding `WM_DISPLAYCHANGE` refreshes
        // `state.display` directly from `MonitorFromWindow` without resizing the HWND.
        // SAFETY: Forwards `WM_DISPLAYCHANGE` to the previous `WNDPROC` recorded during subclassing.
        unsafe {
            let _ = CallWindowProcW(prev, hwnd, WM_DISPLAYCHANGE, WPARAM(0), LPARAM(0));
        }
    }
    Some((monitor, changed))
}

unsafe fn handle_wm_windowposchanged_snap(
    hwnd: HWND,
    key: isize,
    monitor: HMONITOR,
    monitor_changed: bool,
) {
    if !monitor_changed {
        return;
    }
    let should_snap = {
        let guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.get(&key).is_some_and(|state| {
            state.is_fullscreen && !state.in_fullscreen_monitor_snap && !state.in_dpi_changed
        })
    };
    // SAFETY: `hwnd` is live on its UI thread; `wr` is stack storage.
    if !should_snap || unsafe { IsIconic(hwnd).as_bool() } {
        return;
    }
    let Some(mon) = monitor_rect(monitor) else {
        return;
    };
    let mut wr = RECT::default();
    // SAFETY: `GetWindowRect` writes to stack storage for a live window.
    if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() || rects_equal(wr, mon) {
        return;
    }
    {
        let mut guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(state) = guard.get_mut(&key) else {
            return;
        };
        if state.in_fullscreen_monitor_snap {
            return;
        }
        state.in_fullscreen_monitor_snap = true;
    }
    struct SnapGuard(isize);
    impl Drop for SnapGuard {
        fn drop(&mut self) {
            if let Some(state) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&self.0)
            {
                state.in_fullscreen_monitor_snap = false;
            }
        }
    }
    let _guard = SnapGuard(key);
    // OS shortcuts like `Win+Shift+Left/Right` between same-DPI monitors with different
    // resolutions move the borderless fullscreen HWND without resizing it to the destination
    // monitor. Snap it to `rcMonitor` so fullscreen always fills the new display.
    // SAFETY: `hwnd` is live on its UI thread and no `WIN_WINDOW_STATES` lock is held.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            mon.left,
            mon.top,
            (mon.right - mon.left).max(1),
            (mon.bottom - mon.top).max(1),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Compensates for three `gpui_platform_windows 0.3.0` (`events.rs::handle_dpi_changed_msg`)
/// platform gaps when crossing displays with different DPIs:
/// 1. Its non-maximized branch calls `SetWindowPos(suggested_rect)` assuming Win32 always emits
///    a nested `WM_SIZE` / `WM_MOVE`. When `SetWindowPos` already placed the HWND at the target
///    monitor rect, Win32 delivers `WM_DPICHANGED` *after* `WM_SIZE` (computed at the old DPI)
///    with a matching `suggested_rect`, so the nested `SetWindowPos` is a no-op and GPUI's
///    `logical_size`, `origin`, and `Window::viewport_size`/`scale_factor` stay stale.
/// 2. Fullscreen windows fall into the non-maximized branch rather than matching `is_maximized`,
///    so OS moves (`Win+Shift+Left/Right`) or live DPI changes apply `suggested_rect` instead of
///    the destination monitor's `rcMonitor`.
/// 3. Exiting fullscreen back to a different-DPI monitor causes Win32 to scale GPUI's saved
///    `StyleAndBounds` restore rect a second time.
unsafe fn handle_wm_dpichanged(
    hwnd: HWND,
    key: isize,
    prev: WNDPROC,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let new_dpi = (wparam.0 & 0xffff) as u32;
    let enter = {
        let mut guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.get_mut(&key).and_then(|state| {
            if state.in_dpi_changed {
                return None;
            }
            state.in_dpi_changed = true;
            if new_dpi > 0 {
                state.scale_factor = f64::from(new_dpi) / 96.0;
            }
            Some((
                state.is_fullscreen,
                state.pending_fullscreen_monitor,
                state.exiting_fullscreen_restore.take(),
            ))
        })
    };
    let Some((is_fullscreen, pending_monitor, exiting_restore)) = enter else {
        // SAFETY: Re-entrant `WM_DPICHANGED` or unregistered HWND forwards directly to `prev`.
        return unsafe { CallWindowProcW(prev, hwnd, WM_DPICHANGED, wparam, lparam) };
    };
    struct DpiGuard(isize);
    impl Drop for DpiGuard {
        fn drop(&mut self) {
            if let Some(state) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&self.0)
            {
                state.in_dpi_changed = false;
            }
        }
    }
    let _guard = DpiGuard(key);

    // SAFETY: `hwnd` is a live window on its UI thread.
    let is_iconic = unsafe { IsIconic(hwnd).as_bool() };
    let target_monitor_rect = if is_fullscreen && !is_iconic {
        // SAFETY: `hwnd` is live on its UI thread; `lparam` points to Win32's `const RECT`
        // for `WM_DPICHANGED` when non-zero.
        let (window_mon, suggested_rect_mon, suggested_origin_mon) = unsafe {
            if lparam.0 != 0 {
                let suggested = *(lparam.0 as *const RECT);
                let win_m = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
                let rect_m = MonitorFromRect(&suggested, MONITOR_DEFAULTTONULL);
                let origin_m = MonitorFromPoint(
                    POINT {
                        x: suggested.left,
                        y: suggested.top,
                    },
                    MONITOR_DEFAULTTONEAREST,
                );
                (
                    monitor_candidate(win_m),
                    monitor_candidate(rect_m),
                    monitor_candidate(origin_m),
                )
            } else {
                let win_m = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                (monitor_candidate(win_m), None, None)
            }
        };
        pending_monitor
            .and_then(|raw| monitor_rect(HMONITOR(raw as *mut _)))
            .or_else(|| {
                select_dpi_changed_monitor_rect(
                    new_dpi,
                    window_mon,
                    suggested_rect_mon,
                    suggested_origin_mon,
                )
            })
    } else {
        None
    };
    let current_window_rect = if !is_fullscreen && !is_iconic && exiting_restore.is_some() {
        let mut rc = RECT::default();
        // SAFETY: `hwnd` is a live window on its UI thread; `rc` is stack storage.
        unsafe { GetWindowRect(hwnd, &mut rc) }
            .is_ok()
            .then_some(rc)
    } else {
        None
    };
    let override_rect = resolve_dpi_changed_rect(
        is_fullscreen,
        is_iconic,
        target_monitor_rect,
        exiting_restore,
        current_window_rect,
        new_dpi,
    );
    let has_exiting_restore = !is_fullscreen && override_rect.is_some();
    if has_exiting_restore && !is_iconic {
        // Win32 has already switched `GetDpiForWindow(hwnd)` to `new_dpi` upon entering
        // `WM_DPICHANGED`. Refresh non-client frame metrics *before* snapshotting
        // `(before_move, before_size)` and forwarding to `prev`, so `gpui_platform_windows`'s
        // `border_offset.update(handle)` reads the new DPI's `GetClientRect` even when its
        // follow-up `SetWindowPos(pre_fs)` is a no-op, and synthetic `WM_SIZE` still runs at
        // the updated scale factor afterwards.
        // SAFETY: `hwnd` is live on its UI thread; only refreshes non-client frame metrics.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
    let (before_move, before_size) = {
        let guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match guard.get(&key) {
            Some(state) => (state.move_msg_gen, state.size_msg_gen),
            // SAFETY: Unregistered HWND forwards directly to `prev`.
            None => return unsafe { CallWindowProcW(prev, hwnd, WM_DPICHANGED, wparam, lparam) },
        }
    };
    let effective_lparam = match override_rect.as_ref() {
        Some(rect) => LPARAM(std::ptr::from_ref(rect) as isize),
        None => lparam,
    };
    // SAFETY: `override_rect` stays alive on the stack for the entire `CallWindowProcW` call.
    let res = unsafe { CallWindowProcW(prev, hwnd, WM_DPICHANGED, wparam, effective_lparam) };

    // SAFETY: `hwnd` is live on its UI thread and no `WIN_WINDOW_STATES` lock is held.
    unsafe {
        let _ = sync_monitor_change(hwnd, key, prev);
    }

    let (after_move, after_size) = {
        let guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match guard.get(&key) {
            Some(state) => (state.move_msg_gen, state.size_msg_gen),
            None => return res,
        }
    };

    // SAFETY: `hwnd` is live on its UI thread; `cli` and `origin` are stack storage.
    if !unsafe { IsIconic(hwnd).as_bool() } {
        if after_size == before_size {
            let mut cli = RECT::default();
            // SAFETY: Forwarding `WM_SIZE` directly to `prev` recomputes `logical_size` with the
            // updated `scale_factor` and delivers `bounds_changed` to GPUI without re-entering
            // `SetWindowPos`.
            if unsafe { GetClientRect(hwnd, &mut cli) }.is_ok() {
                let w = cli.right - cli.left;
                let h = cli.bottom - cli.top;
                if w > 0 && h > 0 {
                    let kind = if unsafe { IsZoomed(hwnd).as_bool() } {
                        SIZE_MAXIMIZED
                    } else {
                        SIZE_RESTORED
                    };
                    unsafe {
                        let _ = CallWindowProcW(
                            prev,
                            hwnd,
                            WM_SIZE,
                            WPARAM(kind as usize),
                            pack_unsigned_lparam(w, h),
                        );
                    }
                }
            }
        }
        if after_move == before_move {
            let mut origin = POINT::default();
            // SAFETY: `ClientToScreen` maps client `(0, 0)` to screen coordinates matching Win32
            // `WM_MOVE`'s `lParam`; forwarding to `prev` recomputes logical `origin` at the new DPI.
            if unsafe { ClientToScreen(hwnd, &mut origin).as_bool() } {
                unsafe {
                    let _ = CallWindowProcW(
                        prev,
                        hwnd,
                        WM_MOVE,
                        WPARAM(0),
                        pack_signed_lparam(origin.x, origin.y),
                    );
                }
            }
        }
    }

    res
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

/// Invisible DWM drop-shadow/resize frame margins (`visible - outer`, clamped `>= 0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FrameInsets {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl FrameInsets {
    fn from_outer_and_visible(outer: RECT, visible: RECT) -> Self {
        Self {
            left: (visible.left - outer.left).max(0),
            top: (visible.top - outer.top).max(0),
            right: (outer.right - visible.right).max(0),
            bottom: (outer.bottom - visible.bottom).max(0),
        }
    }
}

/// Where the pointer holds the window during one interactive move.
///
/// Win32 derives each `WM_MOVING` rect from the previous one, including our snap
/// correction. Snapping that rect directly would cancel every pointer step smaller
/// than the threshold and pin the window to the edge, so the unsnapped position is
/// always rebuilt from the pointer instead (#329).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MoveGrab {
    offset_x: i32,
    offset_y: i32,
    width: i32,
    height: i32,
}

/// Returns where the window would be without snapping. The grab is taken from the first
/// rect of a move and retaken when the size changes (DPI switch, restore from maximized).
fn unsnapped_move_rect(grab: &mut Option<MoveGrab>, cursor: POINT, proposed: RECT) -> RECT {
    let width = proposed.right - proposed.left;
    let height = proposed.bottom - proposed.top;
    let held = match *grab {
        Some(held) if held.width == width && held.height == height => held,
        _ => *grab.insert(MoveGrab {
            offset_x: proposed.left - cursor.x,
            offset_y: proposed.top - cursor.y,
            width,
            height,
        }),
    };
    let left = cursor.x + held.offset_x;
    let top = cursor.y + held.offset_y;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// Magnetic edge-snap distance in logical pixels (scaled by window DPI).
const WINDOW_SNAP_THRESHOLD_LOGICAL_PX: f64 = 12.0;

/// Snaps a dragged window's visible edges to the active monitor work area and visible
/// sibling Iris windows when within `threshold` physical pixels, preserving exact size (#310).
fn snap_window_rect(
    proposed: RECT,
    insets: FrameInsets,
    work: RECT,
    siblings: &[RECT],
    threshold: i32,
) -> RECT {
    if threshold <= 0 || proposed.right <= proposed.left || proposed.bottom <= proposed.top {
        return proposed;
    }
    let vis_left = proposed.left + insets.left;
    let vis_top = proposed.top + insets.top;
    let vis_right = proposed.right - insets.right;
    let vis_bottom = proposed.bottom - insets.bottom;
    if vis_right <= vis_left || vis_bottom <= vis_top {
        return proposed;
    }

    let mut best_dx: Option<i32> = None;
    let mut best_dy: Option<i32> = None;
    let consider = |best: &mut Option<i32>, delta: i32| {
        if delta.abs() <= threshold && best.is_none_or(|cur| delta.abs() < cur.abs()) {
            *best = Some(delta);
        }
    };

    // Active monitor work-area edges (taskbar-aware).
    consider(&mut best_dx, work.left - vis_left);
    consider(&mut best_dx, work.right - vis_right);
    consider(&mut best_dy, work.top - vis_top);
    consider(&mut best_dy, work.bottom - vis_bottom);

    // Adjacent visible sibling Iris windows (dock side-by-side or align corners).
    for sib in siblings {
        if sib.right <= sib.left || sib.bottom <= sib.top {
            continue;
        }
        let y_near = vis_bottom + threshold >= sib.top && vis_top - threshold <= sib.bottom;
        if y_near {
            consider(&mut best_dx, sib.right - vis_left);
            consider(&mut best_dx, sib.left - vis_right);
            consider(&mut best_dx, sib.left - vis_left);
            consider(&mut best_dx, sib.right - vis_right);
        }
        let x_near = vis_right + threshold >= sib.left && vis_left - threshold <= sib.right;
        if x_near {
            consider(&mut best_dy, sib.bottom - vis_top);
            consider(&mut best_dy, sib.top - vis_bottom);
            consider(&mut best_dy, sib.top - vis_top);
            consider(&mut best_dy, sib.bottom - vis_bottom);
        }
    }

    let dx = best_dx.unwrap_or(0);
    let dy = best_dy.unwrap_or(0);
    RECT {
        left: proposed.left + dx,
        top: proposed.top + dy,
        right: proposed.right + dx,
        bottom: proposed.bottom + dy,
    }
}

/// Queries the visible DWM extended frame bounds of `hwnd`, falling back to `GetWindowRect`.
///
/// # Safety
/// `hwnd` must be a valid live Win32 window handle on its UI thread.
unsafe fn visible_frame_rect(hwnd: HWND) -> Option<RECT> {
    let mut vis = RECT::default();
    // SAFETY: Caller guarantees `hwnd` is live; `vis` is valid writable stack storage.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut vis).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if ok && vis.right > vis.left && vis.bottom > vis.top {
        return Some(vis);
    }
    let mut outer = RECT::default();
    // SAFETY: Caller guarantees `hwnd` is live; `outer` is valid writable stack storage.
    if unsafe { GetWindowRect(hwnd, &mut outer).is_ok() }
        && outer.right > outer.left
        && outer.bottom > outer.top
    {
        Some(outer)
    } else {
        None
    }
}

/// Applies magnetic edge snapping during interactive Win32 window drags (`WM_MOVING`).
/// Hold Shift while dragging to temporarily bypass snapping (#310).
///
/// # Safety
/// Caller invokes this from `WM_MOVING` on `hwnd`'s UI thread with a valid writable `RECT*` in `lparam`.
unsafe fn handle_wm_moving(hwnd: HWND, key: isize, lparam: LPARAM) -> bool {
    // SAFETY: Caller guarantees `WM_MOVING` on `hwnd`'s UI thread with valid `RECT*` when non-zero.
    unsafe {
        if lparam.0 == 0 || IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let rect_ptr = lparam.0 as *mut RECT;
        let proposed = *rect_ptr;
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor).is_err() {
            return false;
        }

        let (unsnapped, sibling_keys) = {
            let mut guard = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(st) = guard.get_mut(&key) else {
                return false;
            };
            if st.is_fullscreen {
                return false;
            }
            let unsnapped = unsnapped_move_rect(&mut st.move_grab, cursor, proposed);
            let siblings: Vec<isize> = guard
                .iter()
                .filter_map(|(&other_key, other)| {
                    (other_key != key && !other.minimized && !other.is_fullscreen)
                        .then_some(other_key)
                })
                .collect();
            (unsnapped, siblings)
        };
        *rect_ptr = unsnapped;
        // Holding Shift temporarily disables snapping for pixel-precise placement.
        if (GetAsyncKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 {
            return true;
        }

        let mut outer = RECT::default();
        let insets = if GetWindowRect(hwnd, &mut outer).is_ok()
            && let Some(vis) = visible_frame_rect(hwnd)
        {
            FrameInsets::from_outer_and_visible(outer, vis)
        } else {
            FrameInsets::default()
        };

        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid() {
            return true;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return true;
        }

        let mut siblings = Vec::with_capacity(sibling_keys.len());
        for sib_key in sibling_keys {
            let sib_hwnd = HWND(sib_key as *mut _);
            if IsWindow(Some(sib_hwnd)).as_bool()
                && IsWindowVisible(sib_hwnd).as_bool()
                && !IsIconic(sib_hwnd).as_bool()
                && let Some(sib_vis) = visible_frame_rect(sib_hwnd)
            {
                siblings.push(sib_vis);
            }
        }

        let dpi = GetDpiForWindow(hwnd).max(96);
        let threshold = (WINDOW_SNAP_THRESHOLD_LOGICAL_PX * f64::from(dpi) / 96.0)
            .round()
            .max(8.0) as i32;
        *rect_ptr = snap_window_rect(unsnapped, insets, mi.rcWork, &siblings, threshold);
        true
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

unsafe fn handle_wm_windowposchanging(hwnd: HWND, key: isize, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    // SAFETY: Caller invokes this from `WM_WINDOWPOSCHANGING` on `hwnd`'s UI thread with a
    // non-null writable `WINDOWPOS*` in `lparam`.
    let pos = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
    let (is_fullscreen, pending_mon, has_exiting_restore) = {
        let guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match guard.get(&key) {
            Some(st) => (
                st.is_fullscreen,
                st.pending_fullscreen_monitor,
                st.exiting_fullscreen_restore.is_some(),
            ),
            None => (false, None, false),
        }
    };
    if let Some(raw_mon) = pending_mon {
        // SAFETY: `hwnd` is a live main-thread window; queries style flags without mutation.
        let has_sysmenu = (unsafe { GetWindowLongW(hwnd, GWL_STYLE) } & WS_SYSMENU.0 as i32) != 0;
        let target_rect = monitor_rect(HMONITOR(raw_mon as *mut _));
        if let Some(mon) =
            fullscreen_enter_windowpos_override(is_fullscreen, pos.flags, has_sysmenu, target_rect)
        {
            pos.x = mon.left;
            pos.y = mon.top;
            pos.cx = (mon.right - mon.left).max(1);
            pos.cy = (mon.bottom - mon.top).max(1);
        }
    } else if !is_fullscreen && has_exiting_restore && pos.cx > 0 && pos.cy > 0 {
        let proposed = RECT {
            left: pos.x,
            top: pos.y,
            right: pos.x.saturating_add(pos.cx),
            bottom: pos.y.saturating_add(pos.cy),
        };
        // SAFETY: `proposed` is stack-allocated; checks whether the restore monitor is still live.
        let overlaps = !unsafe { MonitorFromRect(&proposed, MONITOR_DEFAULTTONULL) }.is_invalid();
        let nearest_work = (!overlaps)
            .then(|| {
                let nearest = unsafe { MonitorFromRect(&proposed, MONITOR_DEFAULTTONEAREST) };
                monitor_work_rect(nearest)
            })
            .flatten();
        if let Some(fallback) = fullscreen_exit_offscreen_fallback(
            is_fullscreen,
            has_exiting_restore,
            pos.flags,
            proposed,
            overlaps,
            nearest_work,
        ) {
            if let Some(st) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&key)
            {
                st.exiting_fullscreen_restore = None;
            }
            pos.x = fallback.left;
            pos.y = fallback.top;
            pos.cx = (fallback.right - fallback.left).max(1);
            pos.cy = (fallback.bottom - fallback.top).max(1);
        }
    }
    let pos_copy = *pos;
    begin_window_resize(hwnd, &pos_copy);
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
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                handle_wm_windowposchanging(hwnd, key, lparam);
            }));
            // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        WM_WINDOWPOSCHANGED => {
            // Sync GPUI's `state.display` before `DefWindowProcW` dispatches `WM_MOVE`/`WM_SIZE`
            // so `observe_window_bounds` callbacks (including fullscreen exit return checks)
            // immediately observe the live destination display rather than the previous monitor.
            let monitor_info = catch_unwind(AssertUnwindSafe(|| unsafe {
                sync_monitor_change(hwnd, key, prev)
            }))
            .ok()
            .flatten();
            // SAFETY: Forwards `WM_WINDOWPOSCHANGED` to the previous `WNDPROC` so Win32 dispatches
            // `WM_MOVE` and `WM_SIZE` before checking for cross-monitor fullscreen snapping.
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            if let Some((monitor, monitor_changed)) = monitor_info {
                let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                    handle_wm_windowposchanged_snap(hwnd, key, monitor, monitor_changed);
                }));
            }
            res
        }
        WM_MOVE => {
            if let Some(state) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&key)
            {
                state.move_msg_gen = state.move_msg_gen.wrapping_add(1);
            }
            // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        WM_DPICHANGED => {
            catch_unwind(AssertUnwindSafe(|| unsafe {
                handle_wm_dpichanged(hwnd, key, prev, wparam, lparam)
            }))
            .unwrap_or_else(|_| {
                // SAFETY: Fallback forward if the DPI handler panicked.
                unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
            })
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
                        if !is_minimized {
                            state.size_msg_gen = state.size_msg_gen.wrapping_add(1);
                        }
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
        WM_ENTERSIZEMOVE => {
            if let Some(state) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&key)
            {
                state.exiting_fullscreen_restore = None;
                state.move_grab = None;
            }
            // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        WM_MOVING => {
            // SAFETY: `WM_MOVING` supplies a writable `RECT*` in `lparam` when non-zero; panics are caught.
            let handled = catch_unwind(AssertUnwindSafe(|| unsafe {
                handle_wm_moving(hwnd, key, lparam)
            }))
            .unwrap_or(false);
            if handled {
                LRESULT(1)
            } else {
                // SAFETY: Forwards the Win32 message to the previous `WNDPROC` recorded during subclassing.
                unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
            }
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
                state.exiting_fullscreen_restore = None;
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
    // SAFETY: `top_hwnd` is a valid live window handle owned by this UI thread.
    let last_monitor = unsafe { MonitorFromWindow(top_hwnd, MONITOR_DEFAULTTONULL).0 as isize };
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
                last_monitor,
                move_msg_gen: 0,
                size_msg_gen: 0,
                in_dpi_changed: false,
                in_fullscreen_monitor_snap: false,
                is_fullscreen,
                minimized,
                restore_maximized: false,
                live_resize: false,
                pending_fullscreen_monitor: None,
                fullscreen_restore_rect: None,
                exiting_fullscreen_restore: None,
                aspect_lock: None,
                touch_zoom: None,
                move_grab: None,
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
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        ClientToScreen, MONITOR_DEFAULTTONEAREST, MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowRect,
        RegisterClassW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, WM_DISPLAYCHANGE,
        WM_DPICHANGED, WM_MOVE, WM_NCCALCSIZE, WM_SIZE, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::PCWSTR;

    use super::{
        FullscreenRestoreRect, MonitorCandidate, begin_fullscreen_enter, begin_fullscreen_exit,
        install_window_subclass, monitor_rect, pack_signed_lparam, pack_unsigned_lparam,
        rects_equal, resolve_dpi_changed_rect, scale_restore_rect, select_dpi_changed_monitor_rect,
        uninstall_window_subclass, update_fullscreen_state,
    };

    #[test]
    fn invalid_video_host_cannot_register_a_subclass() {
        let missing = HWND::default();
        assert!(
            install_window_subclass(Arc::new(|_, _| unreachable!()), missing, 1., false).is_err()
        );
        assert!(!super::WIN_WINDOW_STATES.lock().unwrap().contains_key(&0));
    }

    #[test]
    fn dpi_changed_rect_resolution_covers_fullscreen_exit_and_normal_modes() {
        let mon_1 = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let mon_2 = RECT {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1600,
        };
        let saved_d1 = FullscreenRestoreRect {
            rect: RECT {
                left: 300,
                top: 200,
                right: 1580,
                bottom: 920,
            },
            dpi: 168,
        };
        let saved_d2 = FullscreenRestoreRect {
            rect: RECT {
                left: -1920,
                top: 300,
                right: -640,
                bottom: 1020,
            },
            dpi: 144,
        };

        // Fullscreen switching in both directions snaps to the destination monitor's rcMonitor.
        assert_eq!(
            resolve_dpi_changed_rect(true, false, Some(mon_1), None, None, 168),
            Some(mon_1)
        );
        assert_eq!(
            resolve_dpi_changed_rect(true, false, Some(mon_2), None, None, 144),
            Some(mon_2)
        );

        // Minimized windows never override Win32's rect.
        assert_eq!(
            resolve_dpi_changed_rect(
                true,
                true,
                Some(mon_1),
                Some(saved_d1),
                Some(saved_d1.rect),
                168
            ),
            None
        );

        // Normal windowed cross-DPI drags keep Win32's suggested_rect untouched.
        assert_eq!(
            resolve_dpi_changed_rect(false, false, None, None, Some(saved_d1.rect), 144),
            None
        );

        // Exiting fullscreen back onto the original display preserves exact saved dimensions
        // instead of letting Win32 scale them a second time.
        assert_eq!(
            resolve_dpi_changed_rect(false, false, None, Some(saved_d1), Some(saved_d1.rect), 168),
            Some(saved_d1.rect)
        );
        assert_eq!(
            resolve_dpi_changed_rect(false, false, None, Some(saved_d2), Some(saved_d2.rect), 144),
            Some(saved_d2.rect)
        );

        // Stale exiting restore rect (e.g. same-monitor exit followed later by a move to a
        // different rect) does not match `current_window_rect` and falls back to Win32 suggested.
        assert_eq!(
            resolve_dpi_changed_rect(false, false, None, Some(saved_d1), Some(saved_d2.rect), 144),
            None
        );

        // If the original monitor's DPI itself changed while fullscreen, scale cleanly from saved_dpi.
        let rescaled = scale_restore_rect(saved_d1.rect, 168, 192);
        assert_eq!(rescaled.left, 300);
        assert_eq!(rescaled.top, 200);
        assert_eq!(rescaled.right - rescaled.left, 1463);
        assert_eq!(rescaled.bottom - rescaled.top, 823);
    }

    #[test]
    fn select_dpi_changed_monitor_rect_avoids_asymmetric_high_dpi_bounce() {
        // Laptop 1080p @ 200% (192 DPI) on the left + external 4K @ 100% (96 DPI) on the right.
        // Moving fullscreen 4K@100% -> 1080p@200% can yield a 2x-scaled suggested_rect that
        // overlaps the 4K monitor more than the 1080p monitor, causing MonitorFromRect alone to
        // pick the 4K monitor and bounce the fullscreen window back.
        let laptop_1080p_200 = MonitorCandidate {
            rect: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            dpi: Some(192),
        };
        let ext_4k_100 = MonitorCandidate {
            rect: RECT {
                left: 1920,
                top: 0,
                right: 5760,
                bottom: 2160,
            },
            dpi: Some(96),
        };

        // Post-move programmatic move / live DPI change: window is already on laptop (192 DPI),
        // even though suggested_rect spills >50% onto the 4K monitor (96 DPI).
        assert_eq!(
            select_dpi_changed_monitor_rect(
                192,
                Some(laptop_1080p_200),
                Some(ext_4k_100),
                Some(laptop_1080p_200),
            ),
            Some(laptop_1080p_200.rect)
        );

        // Pre-move OS move (`Win+Shift+Left`) with >50% spill: window_monitor and
        // suggested_rect_monitor both report 4K@96 DPI, while suggested_origin lies on laptop@192 DPI.
        assert_eq!(
            select_dpi_changed_monitor_rect(
                192,
                Some(ext_4k_100),
                Some(ext_4k_100),
                Some(laptop_1080p_200),
            ),
            Some(laptop_1080p_200.rect)
        );

        // Pre-move OS move without spill: window_monitor is still old monitor, suggested_rect matches new_dpi.
        assert_eq!(
            select_dpi_changed_monitor_rect(
                192,
                Some(ext_4k_100),
                Some(laptop_1080p_200),
                Some(laptop_1080p_200),
            ),
            Some(laptop_1080p_200.rect)
        );

        // Fallback when effective DPI is unavailable or zero: prefers suggested_rect then window_monitor.
        let laptop_no_dpi = MonitorCandidate {
            dpi: None,
            ..laptop_1080p_200
        };
        let ext_no_dpi = MonitorCandidate {
            dpi: None,
            ..ext_4k_100
        };
        assert_eq!(
            select_dpi_changed_monitor_rect(
                192,
                Some(ext_no_dpi),
                Some(laptop_no_dpi),
                Some(laptop_no_dpi),
            ),
            Some(laptop_1080p_200.rect)
        );
        assert_eq!(
            select_dpi_changed_monitor_rect(0, Some(laptop_1080p_200), None, None),
            Some(laptop_1080p_200.rect)
        );
    }

    #[test]
    fn pack_lparam_roundtrips_negative_secondary_monitor_origins_and_4k_sizes() {
        let lp_neg = pack_signed_lparam(-2560, -1080);
        let x = (lp_neg.0 as u32 & 0xffff) as u16 as i16;
        let y = ((lp_neg.0 as u32 >> 16) & 0xffff) as u16 as i16;
        assert_eq!((x, y), (-2560, -1080));

        let lp_4k = pack_unsigned_lparam(3840, 2160);
        let w = (lp_4k.0 as u32 & 0xffff) as u16;
        let h = ((lp_4k.0 as u32 >> 16) & 0xffff) as u16;
        assert_eq!((w, h), (3840, 2160));
    }

    #[derive(Default)]
    struct MockGpuiWindowState {
        scale_factor: f32,
        logical_size: (f32, f32),
        origin: (f32, f32),
        renderer_size: (u32, u32),
        last_dpi_rect: Option<RECT>,
        resize_events: Vec<((f32, f32), f32)>,
        move_events: Vec<((f32, f32), f32)>,
        display_changes: usize,
        nccalcsize_count: usize,
        nccalcsize_at_last_dpi_change: usize,
    }

    thread_local! {
        static MOCK_GPUI_STATE: RefCell<MockGpuiWindowState> =
            RefCell::new(MockGpuiWindowState::default());
    }

    /// Replicates `gpui_platform_windows 0.3.0`'s `handle_move_msg`, `handle_size_msg`,
    /// `handle_dpi_changed_msg` (non-maximized branch), and `handle_display_change_msg`.
    unsafe extern "system" fn mock_gpui_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_MOVE => {
                let x = (lparam.0 as u32 & 0xffff) as u16 as i16 as f32;
                let y = ((lparam.0 as u32 >> 16) & 0xffff) as u16 as i16 as f32;
                MOCK_GPUI_STATE.with(|cell| {
                    let mut st = cell.borrow_mut();
                    let scale = st.scale_factor.max(0.5);
                    st.origin = (x / scale, y / scale);
                    let origin = st.origin;
                    st.move_events.push((origin, scale));
                });
                LRESULT(0)
            }
            WM_SIZE => {
                let w = ((lparam.0 as u32) & 0xffff).max(1);
                let h = (((lparam.0 as u32) >> 16) & 0xffff).max(1);
                MOCK_GPUI_STATE.with(|cell| {
                    let mut st = cell.borrow_mut();
                    let scale = st.scale_factor.max(0.5);
                    st.renderer_size = (w, h);
                    st.logical_size = (w as f32 / scale, h as f32 / scale);
                    let logical = st.logical_size;
                    st.resize_events.push((logical, scale));
                });
                LRESULT(0)
            }
            WM_NCCALCSIZE => {
                MOCK_GPUI_STATE.with(|cell| {
                    cell.borrow_mut().nccalcsize_count += 1;
                });
                // SAFETY: Forwards `WM_NCCALCSIZE` to Win32's default procedure.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xffff) as f32;
                let new_scale = (new_dpi / 96.0).max(0.5);
                // SAFETY: `WM_DPICHANGED` carries a valid `const RECT*` in `lparam`.
                let rect = unsafe { *(lparam.0 as *const RECT) };
                MOCK_GPUI_STATE.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.scale_factor = new_scale;
                    st.last_dpi_rect = Some(rect);
                    st.nccalcsize_at_last_dpi_change = st.nccalcsize_count;
                });
                // Exact upstream GPUI 0.3.0 behavior: calls SetWindowPos(rect) and relies on it
                // emitting WM_SIZE/WM_MOVE without calling handle_size_change directly.
                // SAFETY: `hwnd` is a live test window on this thread.
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        (rect.right - rect.left).max(1),
                        (rect.bottom - rect.top).max(1),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                MOCK_GPUI_STATE.with(|cell| {
                    cell.borrow_mut().display_changes += 1;
                });
                LRESULT(0)
            }
            // SAFETY: Forwards all other messages to Win32's default procedure.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    struct TestHwnd(HWND);
    impl Drop for TestHwnd {
        fn drop(&mut self) {
            uninstall_window_subclass(self.0);
            // SAFETY: Destroys the test window created on this thread.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    fn create_mock_gpui_window(x: i32, y: i32, w: i32, h: i32, initial_scale: f32) -> TestHwnd {
        static CLASS_SEQ: AtomicUsize = AtomicUsize::new(1);
        let id = CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
        let class_name: Vec<u16> = format!("IrisSubclassDpiTest_{id}\0")
            .encode_utf16()
            .collect();
        MOCK_GPUI_STATE.with(|cell| {
            *cell.borrow_mut() = MockGpuiWindowState {
                scale_factor: initial_scale,
                ..Default::default()
            };
        });
        // SAFETY: Registers a thread-local test window class and creates an unshown tool window.
        let hwnd = unsafe {
            let hinst = HINSTANCE(windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(
                std::ptr::null(),
            ));
            let wc = WNDCLASSW {
                lpfnWndProc: Some(mock_gpui_wndproc),
                hInstance: hinst,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinst),
                None,
            )
            .expect("create mock GPUI HWND")
        };
        TestHwnd(hwnd)
    }

    #[test]
    fn subclass_syncs_gpui_state_across_fullscreen_dpi_switches_in_both_directions_and_exit() {
        let win = create_mock_gpui_window(0, 0, 640, 400, 1.5);
        install_window_subclass(Arc::new(|_, _| {}), win.0, 1.5, true).unwrap();

        let mon = unsafe { MonitorFromWindow(win.0, MONITOR_DEFAULTTONEAREST) };
        let mon_rc = monitor_rect(mon).expect("active monitor rect");
        let mon_w = mon_rc.right - mon_rc.left;
        let mon_h = mon_rc.bottom - mon_rc.top;

        // Place the borderless test window at the exact monitor rect first so a subsequent
        // `WM_DPICHANGED` exercises the no-op nested `SetWindowPos` path (Display 2 1.5x -> Display 1 1.75x).
        // SAFETY: `win.0` is a live test window on this thread.
        unsafe {
            SetWindowPos(
                win.0,
                None,
                mon_rc.left,
                mon_rc.top,
                mon_w,
                mon_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        let mut cli = RECT::default();
        let mut screen_origin = POINT::default();
        // SAFETY: `win.0` is live; stack out-params.
        unsafe {
            GetClientRect(win.0, &mut cli).unwrap();
            assert!(ClientToScreen(win.0, &mut screen_origin).as_bool());
        }
        let cli_w = (cli.right - cli.left) as f32;
        let cli_h = (cli.bottom - cli.top) as f32;

        // Simulate `WM_SIZE` arriving at old 1.5x before `WM_DPICHANGED(168)` with matching rect.
        MOCK_GPUI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.scale_factor = 1.5;
            st.resize_events.clear();
            st.move_events.clear();
        });
        // SAFETY: Sends standard Win32 sizing/DPI messages to our live test HWND.
        unsafe {
            SendMessageW(
                win.0,
                WM_SIZE,
                Some(WPARAM(0)),
                Some(pack_unsigned_lparam(
                    cli.right - cli.left,
                    cli.bottom - cli.top,
                )),
            );
            // Stale `suggested_rect` (simulating `Win+Shift+Right` or wrong-DPI scale) must still
            // snap to `mon_rc`, AND emit synthetic `WM_SIZE`/`WM_MOVE` at 1.75x when rect matches.
            let stale_suggested = RECT {
                left: mon_rc.left,
                top: mon_rc.top,
                right: mon_rc.left + 800,
                bottom: mon_rc.top + 600,
            };
            SendMessageW(
                win.0,
                WM_DPICHANGED,
                Some(WPARAM((168usize << 16) | 168usize)),
                Some(LPARAM(std::ptr::from_ref(&stale_suggested) as isize)),
            );
        }
        MOCK_GPUI_STATE.with(|cell| {
            let st = cell.borrow();
            assert_eq!(st.scale_factor, 1.75);
            assert!(rects_equal(st.last_dpi_rect.unwrap(), mon_rc));
            assert!((st.logical_size.0 - cli_w / 1.75).abs() < 0.01);
            assert!((st.logical_size.1 - cli_h / 1.75).abs() < 0.01);
            assert!((st.origin.0 - screen_origin.x as f32 / 1.75).abs() < 0.01);
            assert!((st.origin.1 - screen_origin.y as f32 / 1.75).abs() < 0.01);
            assert_eq!(st.resize_events.last().unwrap().1, 1.75);
            assert_eq!(st.move_events.last().unwrap().1, 1.75);
        });

        // Reverse direction: 1.75x -> 1.5x (`WM_DPICHANGED(144)` with matching monitor rect).
        MOCK_GPUI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.resize_events.clear();
            st.move_events.clear();
        });
        // SAFETY: Sends standard Win32 sizing/DPI messages to our live test HWND.
        unsafe {
            SendMessageW(
                win.0,
                WM_SIZE,
                Some(WPARAM(0)),
                Some(pack_unsigned_lparam(
                    cli.right - cli.left,
                    cli.bottom - cli.top,
                )),
            );
            SendMessageW(
                win.0,
                WM_DPICHANGED,
                Some(WPARAM((144usize << 16) | 144usize)),
                Some(LPARAM(std::ptr::from_ref(&mon_rc) as isize)),
            );
        }
        MOCK_GPUI_STATE.with(|cell| {
            let st = cell.borrow();
            assert_eq!(st.scale_factor, 1.5);
            assert!(rects_equal(st.last_dpi_rect.unwrap(), mon_rc));
            assert!((st.logical_size.0 - cli_w / 1.5).abs() < 0.01);
            assert!((st.logical_size.1 - cli_h / 1.5).abs() < 0.01);
            assert!((st.origin.0 - screen_origin.x as f32 / 1.5).abs() < 0.01);
            assert!((st.origin.1 - screen_origin.y as f32 / 1.5).abs() < 0.01);
            assert_eq!(st.resize_events.last().unwrap().1, 1.5);
            assert_eq!(st.move_events.last().unwrap().1, 1.5);
        });

        // Exit-fullscreen restore across different DPIs: enter fullscreen from a 900x540 windowed
        // rect, then exit fullscreen with a Win32 double-scaled suggested rect -> exact restore!
        update_fullscreen_state(win.0, false);
        let pre_fs = RECT {
            left: mon_rc.left + 80,
            top: mon_rc.top + 60,
            right: mon_rc.left + 980,
            bottom: mon_rc.top + 600,
        };
        // SAFETY: Positions the live test window to capture its pre-fullscreen rect.
        unsafe {
            SetWindowPos(
                win.0,
                None,
                pre_fs.left,
                pre_fs.top,
                pre_fs.right - pre_fs.left,
                pre_fs.bottom - pre_fs.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        begin_fullscreen_enter(win.0);
        // Simulate saved DPI = 168 (Monitor 1) while fullscreen moved to Monitor 2 (144 DPI).
        {
            let mut guard = super::WIN_WINDOW_STATES.lock().unwrap();
            let st = guard.get_mut(&(win.0.0 as isize)).unwrap();
            st.fullscreen_restore_rect = Some(FullscreenRestoreRect {
                rect: pre_fs,
                dpi: 168,
            });
        }
        begin_fullscreen_exit(win.0);
        // Simulate GPUI's `observe_window_bounds` -> `sync_fullscreen_shell(false)` running inside
        // the exit `SetWindowPos`'s `WM_MOVE` *before* Win32 delivers the trailing `WM_DPICHANGED`.
        update_fullscreen_state(win.0, false);
        let nccalc_before_exit_dpi = MOCK_GPUI_STATE.with(|cell| cell.borrow().nccalcsize_count);
        let bloated_suggested = RECT {
            left: pre_fs.left,
            top: pre_fs.top,
            right: pre_fs.left + 1050,
            bottom: pre_fs.top + 630,
        };
        // SAFETY: Sends `WM_DPICHANGED` simulating Win32 double-scaling on exit fullscreen.
        unsafe {
            SendMessageW(
                win.0,
                WM_DPICHANGED,
                Some(WPARAM((168usize << 16) | 168usize)),
                Some(LPARAM(std::ptr::from_ref(&bloated_suggested) as isize)),
            );
        }
        let mut restored_rc = RECT::default();
        // SAFETY: Queries live test window rect after exit restore.
        unsafe {
            GetWindowRect(win.0, &mut restored_rc).unwrap();
        }
        assert!(rects_equal(restored_rc, pre_fs));
        MOCK_GPUI_STATE.with(|cell| {
            let st = cell.borrow();
            assert_eq!(st.scale_factor, 1.75);
            assert!(rects_equal(st.last_dpi_rect.unwrap(), pre_fs));
            // `SWP_FRAMECHANGED` must run before `prev(WM_DPICHANGED)` so GPUI's
            // `border_offset.update(handle)` reads the new DPI's non-client metrics.
            assert!(st.nccalcsize_at_last_dpi_change > nccalc_before_exit_dpi);
            assert!((st.logical_size.0 - 900.0 / 1.75).abs() < 0.01);
            assert!((st.logical_size.1 - 540.0 / 1.75).abs() < 0.01);
            assert_eq!(st.resize_events.last().unwrap().1, 1.75);
        });

        // After exit completes, a normal windowed `WM_DPICHANGED` passes Win32's suggested rect through.
        update_fullscreen_state(win.0, false);
        let normal_suggested = RECT {
            left: mon_rc.left + 100,
            top: mon_rc.top + 90,
            right: mon_rc.left + 820,
            bottom: mon_rc.top + 530,
        };
        // SAFETY: Sends normal windowed `WM_DPICHANGED` to live test window.
        unsafe {
            SendMessageW(
                win.0,
                WM_DPICHANGED,
                Some(WPARAM((144usize << 16) | 144usize)),
                Some(LPARAM(std::ptr::from_ref(&normal_suggested) as isize)),
            );
        }
        MOCK_GPUI_STATE.with(|cell| {
            let st = cell.borrow();
            assert_eq!(st.scale_factor, 1.5);
            assert!(rects_equal(st.last_dpi_rect.unwrap(), normal_suggested));
        });
    }

    #[test]
    fn snap_window_rect_aligns_visible_edges_to_work_area_and_siblings_without_resizing() {
        use super::{FrameInsets, snap_window_rect};

        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let insets = FrameInsets {
            left: 7,
            top: 0,
            right: 7,
            bottom: 7,
        };

        // Near top-left corner within 12px threshold -> snaps flush to visible work-area edges.
        let near_tl = RECT {
            left: 2, // visible left = 9 (within 12px of 0)
            top: 10, // visible top = 10 (within 12px of 0)
            right: 816,
            bottom: 617,
        };
        let snapped_tl = snap_window_rect(near_tl, insets, work, &[], 12);
        assert_eq!(snapped_tl.left + insets.left, work.left);
        assert_eq!(snapped_tl.top + insets.top, work.top);
        assert_eq!(
            snapped_tl.right - snapped_tl.left,
            near_tl.right - near_tl.left
        );
        assert_eq!(
            snapped_tl.bottom - snapped_tl.top,
            near_tl.bottom - near_tl.top
        );

        // Near bottom-right corner -> snaps visible right/bottom flush to work-area right/bottom.
        let near_br = RECT {
            left: 1105,
            top: 430,
            right: 1918,  // visible right = 1911 (9px from 1920)
            bottom: 1039, // visible bottom = 1032 (8px from 1040)
        };
        let snapped_br = snap_window_rect(near_br, insets, work, &[], 12);
        assert_eq!(snapped_br.right - insets.right, work.right);
        assert_eq!(snapped_br.bottom - insets.bottom, work.bottom);
        assert_eq!(
            snapped_br.right - snapped_br.left,
            near_br.right - near_br.left
        );
        assert_eq!(
            snapped_br.bottom - snapped_br.top,
            near_br.bottom - near_br.top
        );

        // Outside threshold -> completely unchanged.
        let mid = RECT {
            left: 300,
            top: 200,
            right: 1100,
            bottom: 800,
        };
        assert_eq!(snap_window_rect(mid, insets, work, &[], 12), mid);

        // Dock next to a sibling Iris window and align top edges; ignore non-overlapping distant sibling.
        let sibling = RECT {
            left: 100,
            top: 150,
            right: 700,
            bottom: 650,
        };
        let far_sibling = RECT {
            left: 100,
            top: 850,
            right: 705,
            bottom: 1000,
        };
        let near_sib = RECT {
            left: 701, // visible left = 708 (8px right of sibling.right=700)
            top: 156,  // visible top = 156 (6px below sibling.top=150)
            right: 1415,
            bottom: 690, // visible bottom = 683 (33px below sibling.bottom=650)
        };
        let snapped_sib = snap_window_rect(near_sib, insets, work, &[far_sibling, sibling], 12);
        assert_eq!(snapped_sib.left + insets.left, sibling.right);
        assert_eq!(snapped_sib.top + insets.top, sibling.top);
        assert_eq!(
            snapped_sib.right - snapped_sib.left,
            near_sib.right - near_sib.left
        );
    }

    #[test]
    fn slow_drag_leaves_a_snapped_edge_once_the_pointer_passes_the_threshold() {
        use super::{FrameInsets, snap_window_rect, unsnapped_move_rect};

        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let offset = |rect: RECT, dx: i32| RECT {
            left: rect.left + dx,
            right: rect.right + dx,
            ..rect
        };
        // Win32 builds each proposal from the rect the previous message returned.
        let mut grab = None;
        let mut window = RECT {
            left: 30,
            top: 300,
            right: 830,
            bottom: 800,
        };
        let mut cursor = POINT { x: 130, y: 310 };
        let mut step = |window: &mut RECT, dx: i32| {
            cursor.x += dx;
            let proposed = offset(*window, dx);
            let free = unsnapped_move_rect(&mut grab, cursor, proposed);
            *window = snap_window_rect(free, FrameInsets::default(), work, &[], 12);
        };

        for _ in 0..25 {
            step(&mut window, -1);
        }
        assert_eq!(window.left, 0, "snaps at pointer position 5");
        for _ in 0..7 {
            step(&mut window, 1);
        }
        assert_eq!(window.left, 0, "still within the threshold");
        step(&mut window, 1);
        assert_eq!(
            window.left, 13,
            "back under the pointer, however slow the drag"
        );
        step(&mut window, 1);
        assert_eq!(window.left, 14);
        assert_eq!(window.right - window.left, 800);
    }

    #[test]
    fn move_grab_is_retaken_when_the_window_size_changes() {
        use super::unsnapped_move_rect;

        let mut grab = None;
        let before = RECT {
            left: 100,
            top: 100,
            right: 900,
            bottom: 600,
        };
        unsnapped_move_rect(&mut grab, POINT { x: 500, y: 110 }, before);
        let after_dpi_change = RECT {
            left: 200,
            top: 95,
            right: 1400,
            bottom: 845,
        };
        let cursor = POINT { x: 800, y: 110 };
        assert_eq!(
            unsnapped_move_rect(&mut grab, cursor, after_dpi_change),
            after_dpi_change
        );
    }

    #[test]
    fn fullscreen_enter_windowpos_override_redirects_only_borderless_enter_swp() {
        use windows::Win32::UI::WindowsAndMessaging::{
            SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        };

        use super::fullscreen_enter_windowpos_override;

        let mon2 = RECT {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1600,
        };
        let gpui_enter_flags = SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER;

        assert_eq!(
            fullscreen_enter_windowpos_override(true, gpui_enter_flags, false, Some(mon2)),
            Some(mon2)
        );
        // Must ignore non-fullscreen, windowed WS_SYSMENU frames, no-move/no-size/hide calls,
        // non-frame-changed moves, and degenerate rects.
        assert_eq!(
            fullscreen_enter_windowpos_override(false, gpui_enter_flags, false, Some(mon2)),
            None
        );
        assert_eq!(
            fullscreen_enter_windowpos_override(true, gpui_enter_flags, true, Some(mon2)),
            None
        );
        assert_eq!(
            fullscreen_enter_windowpos_override(
                true,
                gpui_enter_flags | SWP_NOMOVE,
                false,
                Some(mon2)
            ),
            None
        );
        assert_eq!(
            fullscreen_enter_windowpos_override(
                true,
                gpui_enter_flags | SWP_NOSIZE,
                false,
                Some(mon2)
            ),
            None
        );
        assert_eq!(
            fullscreen_enter_windowpos_override(
                true,
                gpui_enter_flags | SWP_HIDEWINDOW,
                false,
                Some(mon2)
            ),
            None
        );
        assert_eq!(
            fullscreen_enter_windowpos_override(
                true,
                SWP_NOACTIVATE | SWP_NOZORDER,
                false,
                Some(mon2)
            ),
            None
        );
        assert_eq!(
            fullscreen_enter_windowpos_override(true, gpui_enter_flags, false, None),
            None
        );
    }

    #[test]
    fn fullscreen_exit_offscreen_fallback_preserves_live_monitor_and_clamps_disconnected() {
        use windows::Win32::UI::WindowsAndMessaging::{
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER,
        };

        use super::fullscreen_exit_offscreen_fallback;

        let flags = SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER;
        let orig = RECT {
            left: -2200,
            top: 200,
            right: -920,
            bottom: 920,
        };
        let live_work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };

        // Live original monitor: keep exact pre-fullscreen rect untouched.
        assert_eq!(
            fullscreen_exit_offscreen_fallback(false, true, flags, orig, true, Some(live_work)),
            None
        );

        // Disconnected original monitor: center and clamp onto the nearest live work area.
        assert_eq!(
            fullscreen_exit_offscreen_fallback(false, true, flags, orig, false, Some(live_work)),
            Some(RECT {
                left: 320,
                top: 160,
                right: 1600,
                bottom: 880,
            })
        );

        // Oversized 4K rect from disconnected monitor clamps cleanly inside 1080p work area.
        let oversized = RECT {
            left: -3800,
            top: 0,
            right: -600,
            bottom: 1800,
        };
        assert_eq!(
            fullscreen_exit_offscreen_fallback(
                false,
                true,
                flags,
                oversized,
                false,
                Some(live_work)
            ),
            Some(live_work)
        );

        // Non-exit transitions do not interfere.
        assert_eq!(
            fullscreen_exit_offscreen_fallback(true, true, flags, orig, false, Some(live_work)),
            None
        );
        assert_eq!(
            fullscreen_exit_offscreen_fallback(false, false, flags, orig, false, Some(live_work)),
            None
        );
    }

    #[test]
    fn subclass_preserves_origin_restore_rect_and_maximized_across_cross_display_throws() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SetWindowLongW, WS_SYSMENU,
        };

        use super::{
            begin_fullscreen_enter_on_monitor, set_pending_fullscreen_monitor,
            set_restore_maximized,
        };

        let win = create_mock_gpui_window(0, 0, 640, 400, 1.5);
        install_window_subclass(Arc::new(|_, _| {}), win.0, 1.5, false).unwrap();

        let mon = unsafe { MonitorFromWindow(win.0, MONITOR_DEFAULTTONEAREST) };
        let mon_rc = monitor_rect(mon).expect("active monitor rect");
        let origin_rect = RECT {
            left: mon_rc.left + 90,
            top: mon_rc.top + 70,
            right: mon_rc.left + 890,
            bottom: mon_rc.top + 570,
        };

        // Start windowed on Screen 1 at `origin_rect`, simulating a maximized->throw->return->exit flow.
        // SAFETY: `win.0` is a live test window created on this thread.
        unsafe {
            SetWindowPos(
                win.0,
                None,
                origin_rect.left,
                origin_rect.top,
                origin_rect.right - origin_rect.left,
                origin_rect.bottom - origin_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        set_restore_maximized(win.0, true);
        begin_fullscreen_enter_on_monitor(win.0, Some(mon));

        // Rapid retarget before GPUI's async toggle_fullscreen runs preserves captured `origin_rect`.
        set_pending_fullscreen_monitor(win.0, Some(mon));
        {
            let guard = super::WIN_WINDOW_STATES.lock().unwrap();
            let st = guard.get(&(win.0.0 as isize)).unwrap();
            assert_eq!(
                st.fullscreen_restore_rect.map(|saved| saved.rect),
                Some(origin_rect)
            );
            assert_eq!(st.pending_fullscreen_monitor, Some(mon.0 as isize));
            assert!(st.restore_maximized);
        }

        // A z-order-only SetWindowPos before GPUI's borderless transition must not consume the target.
        // SAFETY: `win.0` is a live test window created on this thread.
        unsafe {
            SetWindowPos(
                win.0,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        {
            let guard = super::WIN_WINDOW_STATES.lock().unwrap();
            let st = guard.get(&(win.0.0 as isize)).unwrap();
            assert_eq!(st.pending_fullscreen_monitor, Some(mon.0 as isize));
        }

        // Simulate GPUI's async `toggle_fullscreen`: strips WS_SYSMENU and calls SetWindowPos with
        // a different rect -> subclass redirects directly to `mon_rc` in place and preserves the request until shell synchronization.
        // SAFETY: `win.0` is a live test window created on this thread.
        unsafe {
            let style = windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(win.0, GWL_STYLE);
            let _ = SetWindowLongW(win.0, GWL_STYLE, style & !(WS_SYSMENU.0 as i32));
            SetWindowPos(
                win.0,
                None,
                origin_rect.left + 12,
                origin_rect.top + 12,
                400,
                300,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .unwrap();
        }
        let mut fs_rc = RECT::default();
        // SAFETY: `win.0` is live; `fs_rc` is stack storage.
        unsafe {
            GetWindowRect(win.0, &mut fs_rc).unwrap();
        }
        assert!(rects_equal(fs_rc, mon_rc));
        // The shell must still know the requested monitor even after the
        // borderless placement, independent of MonitorFromWindow's timing.
        assert_eq!(update_fullscreen_state(win.0, true), (false, Some(mon)));
        assert_eq!(update_fullscreen_state(win.0, true), (false, None));
        {
            let guard = super::WIN_WINDOW_STATES.lock().unwrap();
            let st = guard.get(&(win.0.0 as isize)).unwrap();
            assert_eq!(st.pending_fullscreen_monitor, None);
            assert_eq!(
                st.fullscreen_restore_rect.map(|saved| saved.rect),
                Some(origin_rect)
            );
            assert!(st.restore_maximized);
        }

        // Exit fullscreen (`Esc` after `F12 -> F11` or `F12`): restores `restore_maximized`
        // and preserves `origin_rect` as the exiting DPI restore target.
        begin_fullscreen_exit(win.0);
        assert_eq!(update_fullscreen_state(win.0, false), (true, None));
        {
            let guard = super::WIN_WINDOW_STATES.lock().unwrap();
            let st = guard.get(&(win.0.0 as isize)).unwrap();
            assert_eq!(
                st.exiting_fullscreen_restore.map(|saved| saved.rect),
                Some(origin_rect)
            );
        }
    }
}
