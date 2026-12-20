//! Windows native window, sleep prevention, WIC thumbnail, GDI capture, and
//! same-user named pipe helpers.

mod photo;
pub(super) mod photo_transfer;
pub(crate) use photo::{PhotoPixels, decode_photo};

use std::cell::{LazyCell, OnceCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, mpsc::SyncSender};

use anyhow::Context;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{DisplayId, RenderImage};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs as SeekArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
    SystemMediaTransportControlsButtonPressedEventArgs as ButtonArgs,
    SystemMediaTransportControlsDisplayUpdater, SystemMediaTransportControlsTimelineProperties,
};
use windows::Win32::{
    Foundation::{GENERIC_READ, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmGetWindowAttribute},
        Gdi::{
            ClientToScreen, GetMonitorInfoW, HMONITOR, InvalidateRect, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MonitorFromWindow, ScreenToClient,
        },
        Imaging::{
            CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmapSource,
            IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
            WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
        },
    },
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
        WinRT::{
            ISystemMediaTransportControlsInterop, RO_INIT_SINGLETHREADED, RoInitialize,
            RoUninitialize,
        },
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON, VK_SHIFT,
        },
        Input::Touch::{
            CloseGestureInfoHandle, GESTUREINFO, GID_ZOOM, GetGestureInfo, HGESTUREINFO,
        },
        Shell::{ITaskbarList2, IVirtualDesktopManager, TaskbarList, VirtualDesktopManager},
        WindowsAndMessaging::*,
    },
};
use windows::core::{HSTRING, Interface, PCWSTR, Result as WinResult, factory};

use super::{
    MediaKey, NowPlaying, SafeModePromptChoice, apply_exif_orientation, valid_thumbnail_source,
    win32_messagebox_result_to_choice,
};

// `Window::on_next_frame` runs before GPUI draws the frame. Queueing a private
// native message lets the frame request return through `Window::present` before
// the independent video HWND is moved to its new bounds.
const WM_IRIS_SYNC_VIDEO_UNDERLAY: u32 = WM_APP + 0x4952;
const WM_IRIS_VIDEO_FRAME_READY: u32 = WM_APP + 0x4953;

pub(crate) type UnderlayHwnd = HWND;

fn hwnd(window: &gpui::Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
}

pub(super) fn show_profile_error(message: &str) {
    let text = HSTRING::from(message);
    // SAFETY: Both UTF-16 strings are NUL-terminated and live until the
    // synchronous dialog returns. No owner window exists before GPUI starts.
    unsafe {
        if GetSystemMetrics(SM_CMONITORS) > 0 {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                windows::core::w!("Iris"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

#[allow(dead_code)]
pub(super) fn is_safe_mode_shift_held() -> bool {
    // SAFETY: `GetAsyncKeyState` is a stateless Win32 physical key query safe before GPUI starts.
    unsafe { (GetAsyncKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 }
}

#[allow(dead_code)]
pub(super) fn prompt_safe_mode_choice(title: &str, body: &str) -> SafeModePromptChoice {
    let caption = HSTRING::from(title);
    let text = HSTRING::from(body);
    // SAFETY: Both UTF-16 strings are NUL-terminated and live until the
    // synchronous dialog returns. No owner window exists before GPUI starts.
    unsafe {
        if GetSystemMetrics(SM_CMONITORS) <= 0 {
            return SafeModePromptChoice::SafeMode;
        }
        let result = MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_YESNOCANCEL | MB_ICONWARNING | MB_DEFBUTTON1 | MB_SETFOREGROUND,
        );
        win32_messagebox_result_to_choice(result.0)
    }
}

#[allow(dead_code)]
pub(super) fn show_safe_mode_instance_conflict(title: &str, body: &str) {
    let caption = HSTRING::from(title);
    let text = HSTRING::from(body);
    // SAFETY: Both UTF-16 strings are NUL-terminated and live until the
    // synchronous dialog returns. No owner window exists before GPUI starts.
    unsafe {
        if GetSystemMetrics(SM_CMONITORS) > 0 {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(caption.as_ptr()),
                MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
            );
        }
    }
}

pub(super) fn system_locale_tag() -> Option<String> {
    // `LOCALE_NAME_MAX_LENGTH` is 85 UTF-16 code units including the NUL terminator.
    let mut buf = [0u16; 128];
    let written = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if written <= 0 {
        return None;
    }
    let cap = (written as usize).min(buf.len());
    let len = buf[..cap].iter().position(|&c| c == 0).unwrap_or(cap);
    let tag = String::from_utf16_lossy(&buf[..len]).trim().to_owned();
    (!tag.is_empty()).then_some(tag)
}

pub(super) fn known_screenshot_dir() -> Option<PathBuf> {
    use windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Desktop, FOLDERID_Pictures, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    };

    [FOLDERID_Pictures, FOLDERID_Desktop]
        .into_iter()
        .find_map(|id| unsafe {
            let name = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
            if name.is_null() {
                return None;
            }
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0.cast()));
            path.is_dir().then_some(path)
        })
}

pub(crate) fn next_traffic_light_slot(_window: &gpui::Window) -> Option<super::NativeLightSlot> {
    None
}

pub(crate) fn sync_pin_hover(_window: &gpui::Window, _inside: bool) {}

pub(crate) fn sync_traffic_lights(_window: &gpui::Window, _visible: bool, _titlebar_h: f32) {}

pub(crate) fn mark_app_menus_dirty() {}

pub(crate) fn sync_app_menus() {}

struct CoTaskMemWide(windows::core::PWSTR);

impl Drop for CoTaskMemWide {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `GetCurrentProcessExplicitAppUserModelID`.
            unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(self.0.0.cast())) };
        }
    }
}

struct ComScope(bool);

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances a `S_OK` / `S_FALSE` `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Clears ONLY Iris's own taskbar Jump List (Automatic and Custom destinations) scoped
/// to Iris's current process / AppUserModelID without disturbing other apps' Recent Docs.
pub(super) fn clear_os_recent_documents() {
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;
    use windows::Win32::UI::Shell::{
        ApplicationDestinations, DestinationList, GetCurrentProcessExplicitAppUserModelID,
        IApplicationDestinations, ICustomDestinationList,
    };

    // SAFETY: `COINIT_APARTMENTTHREADED` matches GPUI's STA main thread; `RPC_E_CHANGED_MODE`
    // is handled without calling `CoUninitialize()` so existing MTA/STA state stays intact.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let need_uninit = match super::classify_com_init_hr(hr.0) {
        super::ComInitAction::ProceedAndUninit => true,
        super::ComInitAction::ProceedWithoutUninit => false,
        super::ComInitAction::Abort => {
            log::debug!(
                "CoInitializeEx failed while clearing Windows Jump List: 0x{:08x}",
                hr.0 as u32
            );
            return;
        }
    };
    let _com = ComScope(need_uninit);

    // Release all COM interface pointers strictly before `_com` invokes `CoUninitialize()`.
    unsafe {
        let explicit_app_id = GetCurrentProcessExplicitAppUserModelID()
            .ok()
            .filter(|p| !p.is_null())
            .map(CoTaskMemWide);
        let app_id_ptr = explicit_app_id
            .as_ref()
            .map_or(PCWSTR::null(), |id| PCWSTR(id.0.0));

        match CoCreateInstance::<_, IApplicationDestinations>(
            &ApplicationDestinations,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(dests) => {
                if !app_id_ptr.is_null()
                    && let Err(err) = dests.SetAppID(app_id_ptr)
                {
                    log::debug!("IApplicationDestinations::SetAppID failed: {err}");
                }
                if let Err(err) = dests.RemoveAllDestinations() {
                    log::debug!("IApplicationDestinations::RemoveAllDestinations failed: {err}");
                }
            }
            Err(err) => {
                log::debug!("CoCreateInstance(ApplicationDestinations) failed: {err}");
            }
        }

        match CoCreateInstance::<_, ICustomDestinationList>(
            &DestinationList,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(list) => {
                if let Err(err) = list.DeleteList(app_id_ptr) {
                    log::debug!("ICustomDestinationList::DeleteList failed: {err}");
                }
            }
            Err(err) => {
                log::debug!("CoCreateInstance(DestinationList) failed: {err}");
            }
        }
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn window_visibility(window: &gpui::Window) -> &'static str {
    let Some(hwnd) = hwnd(window) else {
        return "missing";
    };
    // SAFETY: The GPUI callback owns the window for the duration of both
    // queries. A shown window may still be covered by another application.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            "minimized"
        } else if IsWindowVisible(hwnd).as_bool() {
            "shown"
        } else {
            "hidden"
        }
    }
}

/// GPUI's viewport uses the client area. GetWindowRect also includes invisible
/// resize borders, so using it as a pixel origin shifts 1:1 photo samples.
fn client_screen_rect(hwnd: HWND) -> Option<RECT> {
    let mut client = RECT::default();
    // SAFETY: both points and the RECT are writable stack storage. No handles escape.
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
fn disable_window_composition_accent(hwnd: HWND) {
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

/// Applies the Windows 11 rounded-corner policy to the independent video
/// underlay. The underlay is a separate top-level DComp target, so leaving its
/// client rectangle square exposes the opaque backdrop through the host's
/// rounded corners. DWM owns the actual radius and keeps it aligned with the
/// host across DPI and theme changes.
fn round_video_underlay_corners(hwnd: HWND) {
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;
    let preference = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const preference).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Syncs Win32 `DWMWA_USE_IMMERSIVE_DARK_MODE` to the active Iris theme polarity.
///
/// Retained on Windows because `gpui_platform_windows` 0.3.0 leaves
/// `Platform::set_window_appearance` as a no-op and re-applies system dark mode in
/// `ImmersiveColorSet` (`events.rs`).
pub(crate) fn sync_window_appearance(window: &gpui::Window, dark: bool, cx: &gpui::App) {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1: u32 = 19;
    let Some(hwnd) = hwnd(window) else { return };
    let enabled: i32 = i32::from(dark);
    // GPUI owns a borderless client surface, but DWM still paints a one-pixel
    // window border on Windows 11. Match it to the resolved surface color so
    // rounded corners remain a clean curve instead of a black outline.
    const DWMWA_BORDER_COLOR: u32 = 34;
    let bg = crate::theme::ThemeTokens::of(cx).window_bg;
    let border_color = ((bg.b.clamp(0.0, 1.0) * 255.0).round() as u32) << 16
        | ((bg.g.clamp(0.0, 1.0) * 255.0).round() as u32) << 8
        | (bg.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    // The video surface is an independent top-level DComp window. Apply the
    // same DWM attributes to it as the GPUI host, otherwise Windows 11 can
    // leave a black one-pixel outline visible at the host's rounded corners.
    let underlay = registered_underlay_hwnd(hwnd.0 as isize);
    let size = std::mem::size_of::<i32>() as u32;
    unsafe {
        for target in [Some(hwnd), underlay] {
            let Some(target) = target else { continue };
            let hr = DwmSetWindowAttribute(
                target,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const enabled).cast(),
                size,
            );
            if hr < 0 {
                let _ = DwmSetWindowAttribute(
                    target,
                    DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1,
                    (&raw const enabled).cast(),
                    size,
                );
            }
            let _ = DwmSetWindowAttribute(
                target,
                DWMWA_BORDER_COLOR,
                (&raw const border_color).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

pub(crate) fn set_always_on_top(window: &gpui::Window, on: bool) {
    if let Some(top_hwnd) = hwnd(window) {
        let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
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
        sync_registered_underlay_visibility(top_hwnd);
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
        let Some(edge) = super::step_sleep_preventer_refcount(
            &ACTIVE_SLEEP_PREVENTERS,
            &mut self.active,
            active,
        ) else {
            return;
        };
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

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn GetSystemMetricsForDpi(nindex: i32, dpi: u32) -> i32;
}

struct WinWindowState {
    prev_wndproc: WNDPROC,
    prev_wndproc_raw: isize,
    scale_factor: f64,
    is_fullscreen: bool,
    restore_maximized: bool,
    live_resize: bool,
    aspect_lock: Option<super::WindowAspectLock>,
    underlay_hwnd: Option<isize>,
    // Shared with the render worker. True detaches only its video visual and
    // leaves the popup's opaque DComp backdrop in place during handoff.
    underlay_cover: Arc<AtomicBool>,
    // Set by the render worker only after it has rendered the layout that was
    // covered for the native handoff. The UI thread reveals the popup from the
    // corresponding private message, never before the resized swapchain is
    // ready.
    underlay_frame_ready: Arc<AtomicBool>,
    // Readiness is armed only after the matching GPUI frame has been posted.
    // Native resize notifications can wake the renderer before that frame has
    // published its new layout, so an early render must never reveal the popup.
    underlay_ready_armed: bool,
    // A monotonically increasing handoff id prevents a frame rendered before a
    // newer resize or desktop return from revealing the popup for that newer
    // geometry.
    underlay_generation: Arc<AtomicU64>,
    underlay_ready_generation: Arc<AtomicU64>,
    underlay_wake: Option<SyncSender<()>>,
    underlay_sync_timer_id: usize,
    underlay_sync_needed: bool,
    // `DWMWA_CLOAKED` changes during a virtual-desktop switch without
    // necessarily producing a geometry or show message. Keep the transition
    // explicit so the timer can reveal a popup only after a desktop return,
    // instead of racing ordinary minimize/restore frame handoffs.
    host_was_cloaked: bool,
    desktop_return_pending: bool,
    touch_zoom: Option<super::TouchZoom>,
}

static WIN_WINDOW_STATES: LazyLock<Mutex<HashMap<isize, WinWindowState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Virtual Desktop switches can cloak a top-level HWND without delivering a
// geometry message to the subclass. Poll the DWM cloak bit from the UI thread
// so the separate video HWND cannot remain as a stale, click-through overlay.
const UNDERLAY_SYNC_INTERVAL_MS: u32 = 100;
static NEXT_UNDERLAY_SYNC_TIMER_ID: AtomicUsize = AtomicUsize::new(0x4952_0000);

// `IVirtualDesktopManager` is apartment-bound, so keep one instance per UI
// thread. `OnceCell` intentionally retries after a failed COM activation in
// case the host has not initialized its apartment yet on the first sync.
thread_local! {
    static VIRTUAL_DESKTOP_MANAGER: OnceCell<IVirtualDesktopManager> = const { OnceCell::new() };
}

fn registered_underlay_hwnd(top_key: isize) -> Option<HWND> {
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&top_key)
        .and_then(|st| st.underlay_hwnd)
        .map(|raw| HWND(raw as *mut _))
}

fn set_underlay_cover(top_hwnd: HWND, covered: bool) {
    let wake = {
        let mut guard = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(state) = guard.get_mut(&(top_hwnd.0 as isize)) else {
            return;
        };
        let was_covered = state.underlay_cover.swap(covered, Ordering::AcqRel);
        if covered && !was_covered {
            state.underlay_ready_armed = false;
            state.underlay_frame_ready.store(false, Ordering::Release);
            state.underlay_ready_generation.store(0, Ordering::Release);
        }
        state.underlay_wake.clone()
    };
    if let Some(wake) = wake {
        let _ = wake.try_send(());
    }
}

/// Called by the render worker after a covered layout has actually been
/// rendered. Only the UI thread may reveal or move the native popup.
pub(crate) fn underlay_handoff_generation(top_hwnd: HWND) -> Option<u64> {
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(top_hwnd.0 as isize))
        .filter(|state| {
            state.underlay_cover.load(Ordering::Acquire)
                && state.underlay_sync_needed
                && state.underlay_ready_armed
                && !state.underlay_frame_ready.load(Ordering::Acquire)
        })
        .map(|state| state.underlay_generation.load(Ordering::Acquire))
}

pub(crate) fn handoff_frame_ready(top_hwnd: HWND) -> bool {
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(top_hwnd.0 as isize))
        .is_some_and(|state| {
            state.underlay_ready_armed && state.underlay_frame_ready.load(Ordering::Acquire)
        })
}

pub(crate) fn signal_video_underlay_ready(top_hwnd: HWND, generation: u64) {
    let should_post = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(top_hwnd.0 as isize))
        .is_some_and(|state| {
            if !state.underlay_cover.load(Ordering::Acquire)
                || !state.underlay_sync_needed
                || !state.underlay_ready_armed
                || state.underlay_generation.load(Ordering::Acquire) != generation
            {
                return false;
            }
            state
                .underlay_ready_generation
                .store(generation, Ordering::Release);
            state
                .underlay_frame_ready
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        });
    if should_post {
        // SAFETY: The host HWND is owned by the UI thread. Posting is safe from
        // the render worker and avoids touching window geometry off-thread.
        unsafe {
            let _ = PostMessageW(
                Some(top_hwnd),
                WM_IRIS_VIDEO_FRAME_READY,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

fn ready_generation_matches(top_hwnd: HWND) -> bool {
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(top_hwnd.0 as isize))
        .is_some_and(|state| {
            state.underlay_ready_armed
                && state.underlay_frame_ready.load(Ordering::Acquire)
                && state.underlay_ready_generation.load(Ordering::Acquire)
                    == state.underlay_generation.load(Ordering::Acquire)
        })
}

pub(crate) fn underlay_cover(top_hwnd: isize) -> Option<Arc<AtomicBool>> {
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&top_hwnd)
        .map(|state| state.underlay_cover.clone())
}

pub(crate) fn register_video_underlay_wake(top_hwnd: isize, wake: SyncSender<()>) {
    if let Some(state) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&top_hwnd)
    {
        state.underlay_wake = Some(wake);
    }
}

pub(crate) fn unregister_video_underlay_wake(top_hwnd: isize) {
    if let Some(state) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&top_hwnd)
    {
        state.underlay_wake = None;
    }
}

/// Windows renders the GPUI client and Iris video in separate composition surfaces.
/// DWM normally animates the top-level window independently during minimize, restore,
/// and maximize, which leaves the video underlay at its old geometry for part of the
/// transition. Disable only those non-client transitions while the underlay is alive so
/// the border and video surface always move as one atomic window.
fn write_window_transitions_disabled(hwnd: HWND, disabled: bool) -> bool {
    let value = i32::from(disabled);
    // SAFETY: `value` is valid storage for the documented BOOL-sized DWM attribute,
    // and `hwnd` is owned by the current UI thread.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED.0 as u32,
            (&raw const value).cast(),
            std::mem::size_of::<i32>() as u32,
        ) >= 0
    }
}

fn disable_window_transitions(hwnd: HWND) -> Option<bool> {
    let mut previous = 0i32;
    // SAFETY: `previous` is writable storage for the BOOL-sized DWM attribute.
    if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw mut previous).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    }
    .is_err()
    {
        // Do not change a policy whose previous value cannot be read. This keeps
        // teardown from accidentally enabling transitions that the host had
        // disabled before Iris created its video underlay.
        return None;
    }
    write_window_transitions_disabled(hwnd, true).then_some(previous != 0)
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `cloaked` is writable 4-byte stack storage matching `DWMWA_CLOAKED`.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok_and(|()| cloaked != 0)
}

/// Keep the independent video HWND on the same Windows virtual desktop as its
/// GPUI host. Windows can cloak the host without sending a geometry or show
/// message, and an unowned popup otherwise remains a stale click-through
/// surface on the newly selected desktop.
fn sync_virtual_desktop(top_hwnd: HWND, video_hwnd: HWND) -> Option<bool> {
    VIRTUAL_DESKTOP_MANAGER.with(|cell| {
        if cell.get().is_none()
            && let Ok(manager) =
                unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_INPROC_SERVER) }
        {
            let _ = cell.set(manager);
        }
        let manager = cell.get()?;
        let top_current = unsafe {
            manager
                .IsWindowOnCurrentVirtualDesktop(top_hwnd)
                .ok()?
                .as_bool()
        };
        if !top_current {
            return Some(false);
        }

        let desktop_id = unsafe { manager.GetWindowDesktopId(top_hwnd).ok()? };
        let video_current = unsafe {
            manager
                .IsWindowOnCurrentVirtualDesktop(video_hwnd)
                .ok()?
                .as_bool()
        };
        if !video_current {
            // The underlay is an implementation detail and must follow its
            // host. Move it to the host's desktop, then verify the assignment
            // before allowing any reveal. The shell can report the move as
            // successful before the popup has actually switched desktops.
            unsafe {
                manager.MoveWindowToDesktop(video_hwnd, &desktop_id).ok()?;
                return Some(
                    manager
                        .IsWindowOnCurrentVirtualDesktop(video_hwnd)
                        .ok()?
                        .as_bool(),
                );
            }
        }
        Some(true)
    })
}

fn hide_underlay_hwnd(video_hwnd: HWND) {
    // SAFETY: Runs on the UI thread that owns `video_hwnd`.
    unsafe {
        if IsWindow(Some(video_hwnd)).as_bool() {
            let _ = SetWindowPos(
                video_hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
}

fn mark_underlay_sync_needed(top_hwnd: HWND) -> bool {
    let mut states = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(state) = states.get_mut(&(top_hwnd.0 as isize)) else {
        return false;
    };
    let was_needed = state.underlay_sync_needed;
    let was_ready = state.underlay_frame_ready.load(Ordering::Acquire);
    state.underlay_sync_needed = true;
    if !was_needed || was_ready {
        state.underlay_generation.fetch_add(1, Ordering::AcqRel);
        state.underlay_ready_armed = false;
        state.underlay_frame_ready.store(false, Ordering::Release);
        state.underlay_ready_generation.store(0, Ordering::Release);
    }
    !was_needed || was_ready
}

/// Begin a shell/video handoff without invalidating the host. This is used when
/// GPUI changes only the logical video rectangle while the native host HWND
/// keeps the same client geometry. The worker must stay behind the old shell
/// frame until the next presented frame exposes the new rectangle.
fn begin_underlay_frame(top_hwnd: HWND) -> bool {
    if registered_underlay_hwnd(top_hwnd.0 as isize).is_none() {
        return false;
    }
    let first = mark_underlay_sync_needed(top_hwnd);
    set_underlay_cover(top_hwnd, true);
    first
}

fn request_underlay_frame(top_hwnd: HWND) {
    if unsafe { IsWindowVisible(top_hwnd).as_bool() } && mark_underlay_sync_needed(top_hwnd) {
        set_underlay_cover(top_hwnd, true);
        // A native maximize/restore changes only the host window geometry.
        // Leave the popup at its old bounds until the worker commits the
        // matching visual, so the old frame and border move together.
        // Ensure a bounds probe runs even when GPUI reports the same logical
        // viewport size after a native frame change.
        unsafe {
            let _ = InvalidateRect(Some(top_hwnd), None, false);
        }
    }
}

fn clear_underlay_sync_needed(top_hwnd: HWND) {
    if let Some(state) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&(top_hwnd.0 as isize))
    {
        state.underlay_sync_needed = false;
        state.underlay_ready_armed = false;
    }
}

fn arm_underlay_ready(top_hwnd: HWND) {
    let wake = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&(top_hwnd.0 as isize))
        .and_then(|state| {
            if state.underlay_cover.load(Ordering::Acquire) && state.underlay_sync_needed {
                state.underlay_ready_armed = true;
                state.underlay_wake.clone()
            } else {
                None
            }
        });
    if let Some(wake) = wake {
        let _ = wake.try_send(());
    }
}

fn update_host_cloak_state(top_hwnd: HWND, host_cloaked: bool) {
    let mut states = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(state) = states.get_mut(&(top_hwnd.0 as isize)) else {
        return;
    };
    if host_cloaked {
        state.host_was_cloaked = true;
    } else if state.host_was_cloaked {
        state.host_was_cloaked = false;
        state.desktop_return_pending = true;
    }
}

fn desktop_return_pending(top_hwnd: HWND) -> bool {
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(top_hwnd.0 as isize))
        .is_some_and(|state| state.desktop_return_pending)
}

fn clear_desktop_return_pending(top_hwnd: HWND) {
    if let Some(state) = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(&(top_hwnd.0 as isize))
    {
        state.desktop_return_pending = false;
    }
}

pub(crate) fn video_underlay_needs_frame(window: &gpui::Window) -> bool {
    let Some(top_hwnd) = hwnd(window) else {
        return false;
    };
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(top_hwnd.0 as isize))
        .is_some_and(|state| state.underlay_sync_needed)
}

/// Cover the video target before a GPUI frame changes its logical rectangle.
/// The matching `sync_video_underlay_after_frame` call clears the cover only
/// after the shell has been presented.
pub(crate) fn prepare_video_underlay_frame(window: &gpui::Window) {
    if let Some(top_hwnd) = hwnd(window) {
        let _ = begin_underlay_frame(top_hwnd);
    }
}

/// Reconcile visibility and virtual-desktop membership without moving the
/// underlay. Native resize messages can arrive before GPUI has rendered the
/// matching shell frame, so visible geometry is committed by the next-frame
/// callback instead of from the window procedure.
fn underlay_host_visible(top_hwnd: HWND, video_hwnd: HWND) -> anyhow::Result<bool> {
    // SAFETY: Both HWNDs belong to GPUI's UI thread. Never hold
    // `WIN_WINDOW_STATES` across a windowing call that may re-enter us.
    unsafe {
        anyhow::ensure!(
            IsWindow(Some(top_hwnd)).as_bool() && IsWindow(Some(video_hwnd)).as_bool(),
            "video window or its host was destroyed"
        );
        let host_cloaked = is_window_cloaked(top_hwnd);
        update_host_cloak_state(top_hwnd, host_cloaked);
        if IsIconic(top_hwnd).as_bool()
            || !IsWindowVisible(top_hwnd).as_bool()
            || host_cloaked
            // The video target is a separate top-level HWND. If the virtual
            // desktop manager cannot prove that it follows the host, keep the
            // target hidden. Continuing on `None` leaves a click-through
            // surface behind on the wrong desktop when COM activation or a
            // desktop move fails transiently.
            || sync_virtual_desktop(top_hwnd, video_hwnd) != Some(true)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn sync_underlay_visibility(top_hwnd: HWND, video_hwnd: HWND) -> anyhow::Result<bool> {
    if !underlay_host_visible(top_hwnd, video_hwnd)? {
        hide_underlay_hwnd(video_hwnd);
        set_underlay_cover(top_hwnd, true);
        clear_underlay_sync_needed(top_hwnd);
        return Ok(false);
    }
    // SAFETY: Both HWNDs belong to GPUI's UI thread. Never hold
    // `WIN_WINDOW_STATES` across a windowing call that may re-enter us.
    unsafe {
        if !IsWindowVisible(video_hwnd).as_bool() && mark_underlay_sync_needed(top_hwnd) {
            set_underlay_cover(top_hwnd, true);
            // A desktop return can leave both HWNDs otherwise unchanged, so
            // GPUI would not naturally schedule a bounds probe. Invalidate the
            // host to obtain one frame, then show the underlay from the
            // `on_next_frame` callback after the shell has been presented.
            let _ = InvalidateRect(Some(top_hwnd), None, false);
        }
    }
    Ok(true)
}

fn sync_video_underlay(top_hwnd: HWND, video_hwnd: HWND) -> anyhow::Result<()> {
    if !sync_underlay_visibility(top_hwnd, video_hwnd)? {
        return Ok(());
    }
    // The popup must become visible only after the matching GPUI frame has
    // been presented. During a native maximize/restore WM_SIZE sequence the
    // handoff path keeps the popup's existing visibility and only updates its
    // covered bounds. Showing it here would expose the opaque DComp backdrop
    // before the shell frame, which is the visible-window-then-animation
    // flash seen after a video surface is attached.
    sync_underlay_cover_geometry(top_hwnd, video_hwnd)?;
    set_underlay_cover(top_hwnd, false);
    clear_underlay_sync_needed(top_hwnd);
    Ok(())
}

/// Move the popup while its video visual is covered. The black DComp backdrop
/// then covers the host's new client rectangle during the frame handoff, so a
/// maximization cannot expose the desktop around the old popup bounds.
fn sync_underlay_cover_geometry(top_hwnd: HWND, video_hwnd: HWND) -> anyhow::Result<()> {
    // SAFETY: Both HWNDs belong to GPUI's UI thread. Never hold WIN_WINDOW_STATES across
    // SetWindowPos, which may synchronously re-enter our window procedure.
    unsafe {
        anyhow::ensure!(
            IsWindow(Some(top_hwnd)).as_bool() && IsWindow(Some(video_hwnd)).as_bool(),
            "video window or its host was destroyed"
        );
        let rect = client_screen_rect(top_hwnd)
            .ok_or_else(|| anyhow::anyhow!("missing video host bounds"))?;
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w <= 0 || h <= 0 {
            hide_underlay_hwnd(video_hwnd);
            return Ok(());
        }
        let topmost = |hwnd| (GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as i32) != 0;
        if !topmost(top_hwnd) && topmost(video_hwnd) {
            SetWindowPos(
                video_hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            )?;
        }
        let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW;
        SetWindowPos(video_hwnd, Some(top_hwnd), rect.left, rect.top, w, h, flags)?;
    }
    Ok(())
}

fn sync_underlay_zorder(top_hwnd: HWND, video_hwnd: HWND) -> anyhow::Result<()> {
    // Reconcile only stacking order from native callbacks and the periodic
    // desktop check. Geometry remains owned by the presented-frame path.
    unsafe {
        anyhow::ensure!(
            IsWindow(Some(top_hwnd)).as_bool() && IsWindow(Some(video_hwnd)).as_bool(),
            "video window or its host was destroyed"
        );
        let topmost = |hwnd| (GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as i32) != 0;
        if !topmost(top_hwnd) && topmost(video_hwnd) {
            SetWindowPos(
                video_hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            )?;
        }
        SetWindowPos(
            video_hwnd,
            Some(top_hwnd),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )?;
    }
    Ok(())
}

/// Start the post-present handoff while retaining the popup's old bounds. The
/// popup moves only after the worker has committed the matching swapchain.
fn sync_registered_underlay_after_frame(top_hwnd: HWND) {
    let Some(video_hwnd) = registered_underlay_hwnd(top_hwnd.0 as isize) else {
        return;
    };
    // The posted shell-frame callback is the handoff boundary. Invalidate any
    // ready signal produced for an older frame before moving to this geometry.
    let _ = mark_underlay_sync_needed(top_hwnd);
    set_underlay_cover(top_hwnd, true);
    match underlay_host_visible(top_hwnd, video_hwnd) {
        Ok(true) => {
            // Do not let a worker render that raced the native notification
            // reveal the popup. Readiness is armed only after this callback,
            // which is posted after the matching GPUI frame is presented.
            arm_underlay_ready(top_hwnd);
            // Keep the popup at its old bounds until the worker has detached
            // the old visual and committed the replacement frame. Moving it
            // here would expose the old swapchain at the new border for one
            // compositor interval, which is the original separation bug.
        }
        Ok(false) => {
            hide_underlay_hwnd(video_hwnd);
            set_underlay_cover(top_hwnd, true);
            clear_underlay_sync_needed(top_hwnd);
        }
        Err(err) => {
            hide_underlay_hwnd(video_hwnd);
            set_underlay_cover(top_hwnd, true);
            clear_underlay_sync_needed(top_hwnd);
            log::warn!("could not prepare video frame handoff: {err:#}");
        }
    }
}

fn reveal_registered_underlay_if_ready(top_hwnd: HWND) {
    if !ready_generation_matches(top_hwnd) {
        return;
    }
    let Some(video_hwnd) = registered_underlay_hwnd(top_hwnd.0 as isize) else {
        return;
    };
    match underlay_host_visible(top_hwnd, video_hwnd) {
        Ok(true) => {
            if let Err(err) = sync_underlay_cover_geometry(top_hwnd, video_hwnd) {
                // Consume the ready token and request another presented frame.
                // Keeping `frame_ready` set here would leave the popup covered
                // forever because the one-shot WM_FRAME_READY was already
                // handled and no later worker signal would be posted.
                clear_underlay_ready(top_hwnd);
                set_underlay_cover(top_hwnd, true);
                unsafe {
                    let _ = InvalidateRect(Some(top_hwnd), None, false);
                }
                log::warn!("could not reveal rendered video window: {err:#}");
            } else {
                clear_underlay_ready(top_hwnd);
                clear_underlay_sync_needed(top_hwnd);
                set_underlay_cover(top_hwnd, false);
            }
        }
        Ok(false) => {
            hide_underlay_hwnd(video_hwnd);
            set_underlay_cover(top_hwnd, true);
            clear_underlay_sync_needed(top_hwnd);
        }
        Err(err) => {
            hide_underlay_hwnd(video_hwnd);
            set_underlay_cover(top_hwnd, true);
            clear_underlay_sync_needed(top_hwnd);
            log::warn!("could not validate rendered video window: {err:#}");
        }
    }
}

fn clear_underlay_ready(top_hwnd: HWND) {
    let mut guard = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(state) = guard.get_mut(&(top_hwnd.0 as isize)) {
        state.underlay_ready_armed = false;
        state.underlay_ready_generation.store(0, Ordering::Release);
        state.underlay_frame_ready.store(false, Ordering::Release);
    }
}

fn sync_registered_underlay_visibility(top_hwnd: HWND) {
    let Some(video_hwnd) = registered_underlay_hwnd(top_hwnd.0 as isize) else {
        return;
    };
    match sync_underlay_visibility(top_hwnd, video_hwnd) {
        Ok(true) => {
            if let Err(err) = sync_underlay_zorder(top_hwnd, video_hwnd) {
                hide_underlay_hwnd(video_hwnd);
                clear_underlay_sync_needed(top_hwnd);
                log::warn!("could not reconcile video stacking order: {err:#}");
            }
        }
        Ok(false) => {}
        Err(err) => {
            hide_underlay_hwnd(video_hwnd);
            clear_underlay_sync_needed(top_hwnd);
            log::warn!("could not reconcile video visibility: {err:#}");
        }
    }
}

fn timer_needs_underlay_reveal(desktop_return_pending: bool, underlay_visible: bool) -> bool {
    desktop_return_pending && !underlay_visible
}

/// A virtual-desktop return can leave the host visible again without sending
/// a geometry message or producing a GPUI frame. Complete the hidden-popup
/// handoff directly from the polling timer in that case. The host's existing
/// shell frame is already current after the cloak is removed, so this path is
/// safe to reveal without waiting for a bounds probe that Windows may never
/// generate.
fn sync_registered_underlay_from_timer(top_hwnd: HWND) {
    let Some(video_hwnd) = registered_underlay_hwnd(top_hwnd.0 as isize) else {
        return;
    };
    match sync_underlay_visibility(top_hwnd, video_hwnd) {
        Ok(true) => {
            let underlay_visible = unsafe { IsWindowVisible(video_hwnd).as_bool() };
            if timer_needs_underlay_reveal(desktop_return_pending(top_hwnd), underlay_visible) {
                // A desktop return can leave both HWNDs at the same geometry.
                // Start a real render handoff so the popup is never revealed
                // with a stale swapchain. Keep its opaque backdrop visible
                // while the worker produces the matching frame.
                let _ = mark_underlay_sync_needed(top_hwnd);
                set_underlay_cover(top_hwnd, true);
                let _ = unsafe { DwmFlush() };
                if let Err(err) = sync_underlay_cover_geometry(top_hwnd, video_hwnd) {
                    hide_underlay_hwnd(video_hwnd);
                    clear_underlay_sync_needed(top_hwnd);
                    log::warn!("could not position returned video window: {err:#}");
                } else {
                    unsafe {
                        let _ = InvalidateRect(Some(top_hwnd), None, false);
                    }
                }
            } else if let Err(err) = sync_underlay_zorder(top_hwnd, video_hwnd) {
                hide_underlay_hwnd(video_hwnd);
                clear_underlay_sync_needed(top_hwnd);
                log::warn!("could not reconcile video stacking order: {err:#}");
            } else if underlay_visible {
                // Keep the pending bit through the first reveal. The desktop
                // assignment and DWM visibility update can settle on separate
                // ticks after `MoveWindowToDesktop`; clear it only after a
                // later timer has observed the popup visible and reconciled.
                clear_desktop_return_pending(top_hwnd);
            }
        }
        Ok(false) => {}
        Err(err) => {
            hide_underlay_hwnd(video_hwnd);
            clear_underlay_sync_needed(top_hwnd);
            log::warn!("could not reconcile video visibility: {err:#}");
        }
    }
}

fn sync_underlay_proposed_geometry(
    top_hwnd: HWND,
    video_hwnd: HWND,
    position: &WINDOWPOS,
) -> anyhow::Result<()> {
    // WINDOWPOS contains the outer rectangle that Windows is about to commit.
    // Convert it to a client rectangle using the current non-client insets so
    // the independent popup reaches the target bounds before DWM presents the
    // host's new frame.
    unsafe {
        anyhow::ensure!(
            IsWindow(Some(top_hwnd)).as_bool() && IsWindow(Some(video_hwnd)).as_bool(),
            "video window or its host was destroyed"
        );
        let outer = {
            let mut rect = RECT::default();
            GetWindowRect(top_hwnd, &mut rect).context("reading current host bounds")?;
            rect
        };
        let client = client_screen_rect(top_hwnd)
            .ok_or_else(|| anyhow::anyhow!("missing current video host bounds"))?;
        let left_inset = client.left - outer.left;
        let top_inset = client.top - outer.top;
        let right_inset = outer.right - client.right;
        let bottom_inset = outer.bottom - client.bottom;
        let x = if position.flags.contains(SWP_NOMOVE) {
            outer.left
        } else {
            position.x
        };
        let y = if position.flags.contains(SWP_NOMOVE) {
            outer.top
        } else {
            position.y
        };
        let outer_width = if position.flags.contains(SWP_NOSIZE) {
            outer.right - outer.left
        } else {
            position.cx
        };
        let outer_height = if position.flags.contains(SWP_NOSIZE) {
            outer.bottom - outer.top
        } else {
            position.cy
        };
        let width = outer_width - left_inset - right_inset;
        let height = outer_height - top_inset - bottom_inset;
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        SetWindowPos(
            video_hwnd,
            None,
            x + left_inset,
            y + top_inset,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
        )?;
    }
    Ok(())
}

fn is_pure_window_move(position: &WINDOWPOS) -> bool {
    position.flags.contains(SWP_NOSIZE) && !position.flags.contains(SWP_NOMOVE)
}

/// Commit native video geometry directly after GPUI has rendered its matching
/// shell frame. This is the normal visible-path geometry synchronisation.
pub(crate) fn sync_video_underlay_after_frame(window: &gpui::Window) {
    if let Some(top_hwnd) = hwnd(window) {
        // Do not call SetWindowPos from the GPUI frame callback. That callback
        // is invoked before the shell's draw/present pair, so moving the
        // underlay there recreates the one-frame border/video mismatch this
        // path is intended to prevent. PostMessage is delivered after the
        // request-frame callback returns, which is after GPUI presents.
        unsafe {
            let _ = PostMessageW(
                Some(top_hwnd),
                WM_IRIS_SYNC_VIDEO_UNDERLAY,
                WPARAM(0),
                LPARAM(0),
            );
        }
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

/// GPUI 0.3.0 Direct Manipulation registers PT_TOUCHPAD contacts only. Route GID_ZOOM
/// from a touchscreen to the same window's pinch handler outside the native callback.
pub(crate) fn touchscreen_pinches(
    window: &gpui::Window,
) -> Option<futures::channel::mpsc::Receiver<gpui::PinchEvent>> {
    let key = hwnd(window)?.0 as isize;
    let (tx, rx) = futures::channel::mpsc::channel(8);
    let mut states = WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    states.get_mut(&key)?.touch_zoom = Some(super::TouchZoom { baseline: None, tx });
    Some(rx)
}

fn handle_touch_zoom(hwnd: HWND, lparam: LPARAM) -> bool {
    let handle = HGESTUREINFO(lparam.0 as *mut _);
    let mut info = GESTUREINFO {
        cbSize: std::mem::size_of::<GESTUREINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: WM_GESTURE carries a valid HGESTUREINFO until consumed or forwarded.
    // Only close handles we consume. The previous procedure owns all other messages.
    if unsafe { GetGestureInfo(handle, &mut info) }.is_err() || info.dwID != GID_ZOOM.0 {
        return false;
    }
    let mut point = POINT {
        x: info.ptsLocation.x.into(),
        y: info.ptsLocation.y.into(),
    };
    if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
        return false;
    }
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
    let _ = unsafe { CloseGestureInfoHandle(handle) };
    true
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
        WM_IRIS_SYNC_VIDEO_UNDERLAY => {
            // GPUI's present has returned before this posted message is
            // dispatched, but DWM may still be holding the new shell frame in
            // its queue. Flush that frame before moving the hidden video popup
            // to the matching bounds. The popup is revealed only after the
            // render worker reports a completed swapchain resize and present.
            let _ = unsafe { DwmFlush() };
            let _ = catch_unwind(AssertUnwindSafe(|| {
                sync_registered_underlay_after_frame(hwnd)
            }));
            LRESULT(0)
        }
        WM_IRIS_VIDEO_FRAME_READY => {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _ = unsafe { DwmFlush() };
                reveal_registered_underlay_if_ready(hwnd);
            }));
            LRESULT(0)
        }
        WM_GESTURE
            if catch_unwind(AssertUnwindSafe(|| handle_touch_zoom(hwnd, lparam)))
                .unwrap_or(false) =>
        {
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                handle_wm_getminmaxinfo(hwnd, key, lparam);
            }));
            res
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
            let handled = catch_unwind(AssertUnwindSafe(|| unsafe {
                handle_wm_sizing(hwnd, key, wparam, lparam)
            }))
            .unwrap_or(false);
            if handled {
                LRESULT(1)
            } else {
                unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
            }
        }
        WM_EXITSIZEMOVE => {
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            let was_live_resize = if let Some(state) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&key)
            {
                let was_live_resize = state.live_resize;
                state.live_resize = false;
                was_live_resize
            } else {
                false
            };
            // Keep only visibility in the native callback. Geometry is moved
            // by the next-frame hook after GPUI presents the resized shell.
            let _ = catch_unwind(AssertUnwindSafe(|| {
                sync_registered_underlay_visibility(hwnd)
            }));
            if was_live_resize {
                request_underlay_frame(hwnd);
            }
            res
        }
        WM_WINDOWPOSCHANGING => {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if lparam.0 != 0
                    && let Some(video_hwnd) = registered_underlay_hwnd(key)
                    && let Err(error) = unsafe {
                        sync_underlay_proposed_geometry(
                            hwnd,
                            video_hwnd,
                            &*(lparam.0 as *const WINDOWPOS),
                        )
                    }
                {
                    log::warn!("could not pre-position video window: {error:#}");
                }
            }));
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        WM_WINDOWPOSCHANGED => {
            let pure_move =
                lparam.0 != 0 && unsafe { is_pure_window_move(&*(lparam.0 as *const WINDOWPOS)) };
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            let _ = catch_unwind(AssertUnwindSafe(|| {
                sync_registered_underlay_visibility(hwnd)
            }));
            if !pure_move {
                request_underlay_frame(hwnd);
            }
            res
        }
        WM_DPICHANGED | WM_ACTIVATE | WM_DISPLAYCHANGE | WM_DWMCOMPOSITIONCHANGED => {
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            let _ = catch_unwind(AssertUnwindSafe(|| {
                sync_registered_underlay_visibility(hwnd)
            }));
            request_underlay_frame(hwnd);
            res
        }
        WM_TIMER => {
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            let timer_id = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&key)
                .map(|state| state.underlay_sync_timer_id);
            if timer_id.is_some_and(|id| wparam.0 == id) {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    sync_registered_underlay_from_timer(hwnd)
                }));
            }
            res
        }
        WM_SHOWWINDOW => {
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if wparam.0 == 0 {
                    if let Some(video_hwnd) = registered_underlay_hwnd(key) {
                        hide_underlay_hwnd(video_hwnd);
                    }
                    set_underlay_cover(hwnd, true);
                    clear_underlay_sync_needed(hwnd);
                } else {
                    sync_registered_underlay_visibility(hwnd);
                    request_underlay_frame(hwnd);
                }
            }));
            res
        }
        WM_SIZE => {
            let res = unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if wparam.0 == SIZE_MINIMIZED as usize {
                    if let Some(video_hwnd) = registered_underlay_hwnd(key) {
                        hide_underlay_hwnd(video_hwnd);
                    }
                    set_underlay_cover(hwnd, true);
                    clear_underlay_sync_needed(hwnd);
                } else {
                    sync_registered_underlay_visibility(hwnd);
                    request_underlay_frame(hwnd);
                }
            }));
            res
        }
        WM_DESTROY => {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let video_hwnd = {
                    let mut guard = WIN_WINDOW_STATES
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    guard
                        .get_mut(&key)
                        .and_then(|st| st.underlay_hwnd.take())
                        .map(|raw| HWND(raw as *mut _))
                };
                if let Some(video_hwnd) = video_hwnd {
                    // Hide immediately so the underlay never lingers while GPUI tears down
                    // `WinVideoSurface`; `WinVideoSurface::drop` joins its DComp worker
                    // strictly BEFORE calling `DestroyWindow(video_hwnd)`.
                    hide_underlay_hwnd(video_hwnd);
                }
            }));
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        WM_NCDESTROY => {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let removed = WIN_WINDOW_STATES
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
                if let Some(st) = removed {
                    // `WM_NCDESTROY` is also a valid teardown path when GPUI
                    // destroys the host before the video surface drops. Do
                    // not leave a per-window timer associated with a HWND
                    // whose subclass is about to be restored.
                    unsafe {
                        let _ = KillTimer(Some(hwnd), st.underlay_sync_timer_id);
                    }
                    if let Some(raw) = st.underlay_hwnd {
                        hide_underlay_hwnd(HWND(raw as *mut _));
                    }
                    unsafe {
                        if GetWindowLongPtrW(hwnd, GWLP_WNDPROC)
                            == window_subclass_wndproc as *const () as isize
                        {
                            let _ = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, st.prev_wndproc_raw);
                        }
                    }
                }
            }));
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) },
    }
}

fn install_window_subclass(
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
    let prev_wndproc = unsafe { std::mem::transmute::<isize, WNDPROC>(prev_raw) };
    let underlay_sync_timer_id = NEXT_UNDERLAY_SYNC_TIMER_ID.fetch_add(1, Ordering::Relaxed);
    WIN_WINDOW_STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            key,
            WinWindowState {
                prev_wndproc,
                prev_wndproc_raw: prev_raw,
                scale_factor,
                is_fullscreen,
                restore_maximized: false,
                live_resize: false,
                aspect_lock: None,
                underlay_hwnd: None,
                underlay_cover: Arc::new(AtomicBool::new(false)),
                underlay_frame_ready: Arc::new(AtomicBool::new(false)),
                underlay_ready_armed: false,
                underlay_generation: Arc::new(AtomicU64::new(0)),
                underlay_ready_generation: Arc::new(AtomicU64::new(0)),
                underlay_wake: None,
                underlay_sync_timer_id,
                underlay_sync_needed: false,
                host_was_cloaked: false,
                desktop_return_pending: false,
                touch_zoom: None,
            },
        );
    // A virtual-desktop switch may update DWMWA_CLOAKED without sending a
    // geometry notification. Keep the polling timer on the GPUI UI thread so
    // SetWindowPos/ShowWindow never run concurrently with the host window proc.
    if unsafe {
        SetTimer(
            Some(top_hwnd),
            underlay_sync_timer_id,
            UNDERLAY_SYNC_INTERVAL_MS,
            None,
        )
    } == 0
    {
        WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        unsafe {
            let _ = SetWindowLongPtrW(top_hwnd, GWLP_WNDPROC, prev_raw);
        }
        anyhow::bail!("installing video underlay sync timer failed");
    }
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
    // The timer is per-HWND and is removed before restoring the previous
    // window procedure. This also covers failed surface attachment paths.
    unsafe {
        let _ = KillTimer(Some(top_hwnd), state.underlay_sync_timer_id);
    }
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

const UNDERLAY_CLASS_NAME: PCWSTR = windows::core::w!("IrisVideoUnderlay");

unsafe extern "system" fn underlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn register_underlay_class(hinst: HINSTANCE) -> anyhow::Result<()> {
    static REGISTERED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(underlay_wndproc),
                hInstance: hinst,
                lpszClassName: UNDERLAY_CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: `wc` points to a static class name and valid `underlay_wndproc`.
            let atom = unsafe { RegisterClassExW(&wc) };
            if atom == 0 {
                Err(format!(
                    "RegisterClassExW(IrisVideoUnderlay) failed: {}",
                    std::io::Error::last_os_error()
                ))
            } else {
                Ok(())
            }
        })
        .clone()
        .map_err(anyhow::Error::msg)
}

/// Unowned click-through Win32 popup HWND hosting Iris's DirectComposition video target
/// directly behind GPUI's transparent top-level HWND.
///
/// Created and dropped on the UI thread; drop strictly AFTER the video worker exits and
/// releases its `IDCompositionTarget`.
pub(crate) struct WinVideoUnderlay {
    top_hwnd: HWND,
    video_hwnd: HWND,
    underlay_cover: Arc<AtomicBool>,
    previous_transitions_disabled: Option<bool>,
    previous_video_transitions_disabled: Option<bool>,
}

impl WinVideoUnderlay {
    pub(crate) fn create(window: &gpui::Window) -> anyhow::Result<Self> {
        let top_hwnd = hwnd(window).ok_or_else(|| anyhow::anyhow!("missing Win32 HWND"))?;
        disable_window_composition_accent(top_hwnd);

        // SAFETY: Runs on GPUI's UI thread; `GetModuleHandleW(null)` yields the executable module.
        let module = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null())
        };
        anyhow::ensure!(!module.is_null(), "GetModuleHandleW failed");
        let hinst = HINSTANCE(module);
        register_underlay_class(hinst)?;

        // The popup stays hidden until registration and the first successful position update.
        // Unowned (`hwndParent = None`) popup: owned popups and `WS_CHILD` windows always
        // render above their owner/parent, whereas our DComp target must sit strictly behind
        // GPUI 0.3.0's `topmost = false` DComp target on `top_hwnd`.
        let ex_style =
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW;
        // SAFETY: Runs on the UI thread with the registered class and valid bounds.
        let video_hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                UNDERLAY_CLASS_NAME,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst),
                None,
            )?
        };
        round_video_underlay_corners(video_hwnd);
        // Install the host subclass only after all class and popup creation steps
        // succeed. If subclassing fails, release the popup immediately instead of
        // leaving a hidden HWND behind with no owning surface.
        if let Err(error) = install_window_subclass(
            top_hwnd,
            f64::from(window.scale_factor()).max(1.0),
            window.is_fullscreen(),
        ) {
            // SAFETY: The popup was created on this UI thread and has no owner.
            unsafe {
                let _ = DestroyWindow(video_hwnd);
            }
            return Err(error);
        }
        // Own the popup before any fallible operation. Drop also undoes a partial registration.
        // Set the transition policy only after every operation above that can fail, so a
        // failed surface creation never leaves the host window with animation disabled.
        let previous_transitions_disabled = disable_window_transitions(top_hwnd);
        // The video is a separate top-level DWM target. Give it the same
        // transition policy as the host so a shell minimize/maximize cannot
        // animate one target while the other jumps to its final bounds.
        let previous_video_transitions_disabled = disable_window_transitions(video_hwnd);
        let underlay = Self {
            top_hwnd,
            video_hwnd,
            underlay_cover: underlay_cover(top_hwnd.0 as isize)
                .ok_or_else(|| anyhow::anyhow!("video host cover state missing"))?,
            previous_transitions_disabled,
            previous_video_transitions_disabled,
        };
        {
            let mut guard = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let state = guard
                .get_mut(&(top_hwnd.0 as isize))
                .ok_or_else(|| anyhow::anyhow!("video host closed during popup creation"))?;
            anyhow::ensure!(
                state.underlay_hwnd.is_none(),
                "video host already has a popup"
            );
            state.underlay_hwnd = Some(video_hwnd.0 as isize);
        }
        sync_video_underlay(top_hwnd, video_hwnd)?;
        Ok(underlay)
    }

    pub(crate) fn top_hwnd(&self) -> isize {
        self.top_hwnd.0 as isize
    }

    pub(crate) fn video_hwnd(&self) -> isize {
        self.video_hwnd.0 as isize
    }

    pub(crate) fn underlay_cover(&self) -> Arc<AtomicBool> {
        self.underlay_cover.clone()
    }
}

impl Drop for WinVideoUnderlay {
    fn drop(&mut self) {
        let top_key = self.top_hwnd.0 as isize;
        let video_key = self.video_hwnd.0 as isize;
        {
            let mut guard = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(st) = guard.get_mut(&top_key)
                && st.underlay_hwnd == Some(video_key)
            {
                st.underlay_hwnd = None;
            }
        }
        // SAFETY: Runs on the UI thread strictly after `WinVideoSurface::shutdown` joins
        // its render worker and drops `IDCompositionTarget`.
        unsafe {
            if IsWindow(Some(self.video_hwnd)).as_bool() {
                if let Some(previous) = self.previous_video_transitions_disabled {
                    let _ = write_window_transitions_disabled(self.video_hwnd, previous);
                }
                let _ = DestroyWindow(self.video_hwnd);
            }
        }
        if let Some(previous) = self.previous_transitions_disabled {
            // Restore the shell's prior policy only after the separate video surface
            // has been destroyed, including hosts that had already disabled transitions.
            let _ = write_window_transitions_disabled(self.top_hwnd, previous);
        }
        // The video surface owns the host subclass. Remove it after the popup is
        // gone so a failed attach or a later surface teardown cannot leave a stale
        // global state entry or intercept messages without a video underlay.
        uninstall_window_subclass(self.top_hwnd);
    }
}

// GPUI initializes the window thread as an STA. Balance our WinRT reference
// on that thread, after releasing the window's controls and delegates.
struct WinRtApartment(std::marker::PhantomData<std::rc::Rc<()>>);

impl Drop for WinRtApartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

type OpenControls = Box<dyn FnOnce() -> Option<TransportControls>>;

pub(crate) struct MediaKeyBridge {
    controls: LazyCell<Option<TransportControls>, OpenControls>,
}

struct TransportControls {
    controls: SystemMediaTransportControls,
    display: SystemMediaTransportControlsDisplayUpdater,
    timeline: SystemMediaTransportControlsTimelineProperties,
    buttons: i64,
    seek: i64,
    published: Option<(MediaPlaybackType, String)>,
    _apartment: WinRtApartment,
}

const TICKS_PER_SECOND: f64 = 10_000_000.;

fn timeline_ticks(seconds: f64) -> i64 {
    if seconds.is_finite() {
        (seconds.max(0.) * TICKS_PER_SECOND).round() as i64
    } else {
        0
    }
}

fn smtc_playback_rate(speed: f64) -> f64 {
    if speed.is_finite() && speed > 0. {
        speed
    } else {
        1.0
    }
}

impl MediaKeyBridge {
    /// Windows SMTC is attached per HWND via [`Self::attach`], not process-wide.
    pub(crate) fn attach_app() -> Option<(Self, UnboundedReceiver<MediaKey>)> {
        None
    }

    pub(crate) fn attach(window: &gpui::Window) -> Option<(Self, UnboundedReceiver<MediaKey>)> {
        let hwnd = hwnd(window)?;
        let (tx, rx) = unbounded();
        // GetForWindow and WinRT activation are synchronous. Photos and idle
        // windows have no Now Playing metadata and never need an SMTC session.
        // The bridge stays on the window STA and is dropped before its HWND.
        let open: OpenControls = Box::new(move || {
            TransportControls::for_window(hwnd, tx)
                .inspect_err(|err| log::warn!("Could not attach Windows media controls: {err}"))
                .ok()
        });
        Some((
            Self {
                controls: LazyCell::new(open),
            },
            rx,
        ))
    }

    pub(crate) fn update_now_playing(&mut self, media: Option<NowPlaying<'_>>) {
        let controls = if media.is_some() {
            LazyCell::force_mut(&mut self.controls).as_mut()
        } else {
            // Clear an existing session on stop or a switch to photos.
            LazyCell::get_mut(&mut self.controls).and_then(Option::as_mut)
        };
        if let Some(controls) = controls
            && let Err(err) = controls.publish(media)
        {
            log::warn!("Could not update Windows media controls: {err}");
        }
    }
}

impl TransportControls {
    fn for_window(hwnd: HWND, tx: UnboundedSender<MediaKey>) -> WinResult<Self> {
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
        let apartment = WinRtApartment(std::marker::PhantomData);
        let interop =
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        let controls: SystemMediaTransportControls = unsafe { interop.GetForWindow(hwnd)? };
        controls.SetIsEnabled(false)?;
        controls.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        let display = controls.DisplayUpdater()?;
        let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
        timeline.SetStartTime(TimeSpan::default())?;
        timeline.SetMinSeekTime(TimeSpan::default())?;
        let button_tx = tx.clone();
        let button_handler =
            TypedEventHandler::<SystemMediaTransportControls, ButtonArgs>::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let key = match args.Button()? {
                        Button::Play => MediaKey::Play,
                        Button::Pause => MediaKey::Pause,
                        Button::Next => MediaKey::Next,
                        Button::Previous => MediaKey::Prev,
                        _ => return Ok(()),
                    };
                    let _ = button_tx.unbounded_send(key);
                }
                Ok(())
            });
        let buttons = controls.ButtonPressed(&button_handler)?;
        let seek_handler =
            TypedEventHandler::<SystemMediaTransportControls, SeekArgs>::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let ticks = args.RequestedPlaybackPosition()?.Duration;
                    let _ =
                        tx.unbounded_send(MediaKey::Seek(ticks.max(0) as f64 / TICKS_PER_SECOND));
                }
                Ok(())
            });
        let seek = match controls.PlaybackPositionChangeRequested(&seek_handler) {
            Ok(token) => token,
            Err(err) => {
                let _ = controls.RemoveButtonPressed(buttons);
                return Err(err);
            }
        };
        Ok(Self {
            controls,
            display,
            timeline,
            buttons,
            seek,
            published: None,
            _apartment: apartment,
        })
    }

    fn publish(&mut self, media: Option<NowPlaying<'_>>) -> WinResult<()> {
        let Some(media) = media else {
            if self.published.is_some() {
                self.controls.SetIsEnabled(false)?;
                self.controls
                    .SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
                self.display.ClearAll()?;
                self.display.Update()?;
                self.published = None;
            }
            return Ok(());
        };
        let kind = if media.is_video {
            MediaPlaybackType::Video
        } else {
            MediaPlaybackType::Music
        };
        if self.published.as_ref().is_none_or(|(last_kind, title)| {
            *last_kind != kind || title.as_str() != media.title.as_ref()
        }) {
            self.display.ClearAll()?;
            self.display.SetType(kind)?;
            let title = HSTRING::from(media.title.as_ref());
            if media.is_video {
                self.display.VideoProperties()?.SetTitle(&title)?;
            } else {
                self.display.MusicProperties()?.SetTitle(&title)?;
            }
            self.display.Update()?;
            self.controls.SetIsEnabled(true)?;
            self.published = Some((kind, media.title.into_owned()));
        }
        let state = media.state;
        let status = if state.ended {
            MediaPlaybackStatus::Stopped
        } else if !state.loaded {
            MediaPlaybackStatus::Changing
        } else if state.paused {
            MediaPlaybackStatus::Paused
        } else {
            MediaPlaybackStatus::Playing
        };
        self.controls.SetPlaybackStatus(status)?;
        self.controls
            .SetPlaybackRate(smtc_playback_rate(state.speed))?;
        let end = TimeSpan {
            Duration: timeline_ticks(state.duration),
        };
        let position = TimeSpan {
            Duration: timeline_ticks(state.time_pos).min(end.Duration),
        };
        self.timeline.SetEndTime(end)?;
        self.timeline.SetMaxSeekTime(end)?;
        self.timeline.SetPosition(position)?;
        self.controls.UpdateTimelineProperties(&self.timeline)
    }
}

impl Drop for TransportControls {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.buttons);
        let _ = self
            .controls
            .RemovePlaybackPositionChangeRequested(self.seek);
        let _ = self.controls.SetIsEnabled(false);
        let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = self.display.ClearAll();
        let _ = self.display.Update();
    }
}

/// Fast native WIC thumbnail decoder (supports embedded EXIF thumbnails,
/// hardware-friendly downscaling, and system HEIC/WebP codecs when installed).
pub(super) fn decode_thumbnail_wic(path: &Path, max_dim: u32) -> Option<Arc<RenderImage>> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let com_init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = (|| -> Option<Arc<RenderImage>> {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let decoder = factory
                .CreateDecoderFromFilename(
                    PCWSTR(wide.as_ptr()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let source: IWICBitmapSource = frame.cast().ok()?;
            let (mut sw, mut sh) = (0u32, 0u32);
            source.GetSize(&mut sw, &mut sh).ok()?;
            if !valid_thumbnail_source(sw.into(), sh.into()) {
                return None;
            }
            let long = sw.max(sh);
            let (dw, dh) = if long > max_dim {
                let ratio = max_dim as f64 / long as f64;
                (
                    (sw as f64 * ratio).round().max(1.) as u32,
                    (sh as f64 * ratio).round().max(1.) as u32,
                )
            } else {
                (sw, sh)
            };
            // Prefer a bounded embedded thumbnail when it has enough pixels
            // for the request and preserves the source aspect ratio.
            let (source, sw, sh) = frame
                .GetThumbnail()
                .ok()
                .and_then(|thumbnail| {
                    let (mut w, mut h) = (0u32, 0u32);
                    thumbnail.GetSize(&mut w, &mut h).ok()?;
                    if !valid_thumbnail_source(w.into(), h.into()) || w < dw || h < dh {
                        return None;
                    }
                    let ratio_error = (i64::from(w) * i64::from(sh) - i64::from(h) * i64::from(sw))
                        .unsigned_abs();
                    (ratio_error <= u64::from(long)).then_some((thumbnail, w, h))
                })
                .unwrap_or((source, sw, sh));
            let scaled: IWICBitmapSource = if (dw, dh) != (sw, sh) {
                let scaler = factory.CreateBitmapScaler().ok()?;
                scaler
                    .Initialize(&source, dw, dh, WICBitmapInterpolationModeFant)
                    .ok()?;
                scaler.cast().ok()?
            } else {
                source
            };
            let conv = factory.CreateFormatConverter().ok()?;
            conv.Initialize(
                &scaled,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
            let stride = dw.checked_mul(4)?;
            let total = (stride as usize).checked_mul(dh as usize)?;
            let mut pixels = vec![0u8; total];
            conv.CopyPixels(std::ptr::null(), stride, &mut pixels)
                .ok()?;
            let orientation = iris_core::photo::exif_orientation(path);
            let buf = image::RgbaImage::from_raw(dw, dh, pixels)?;
            let buf = if orientation != 1 {
                apply_exif_orientation(image::DynamicImage::ImageRgba8(buf), orientation)
                    .into_rgba8()
            } else {
                buf
            };
            Some(Arc::new(RenderImage::new([image::Frame::new(buf)])))
        })();
        if com_init {
            CoUninitialize();
        }
        res
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn synth_key_up(
    window: &gpui::Window,
    button: gpui::KeyboardButton,
) -> Option<Box<dyn FnOnce() -> bool>> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MAPVK_VK_TO_VSC, MapVirtualKeyW, VK_RETURN, VK_SPACE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;

    let hwnd = hwnd(window)?;
    let key = match button {
        gpui::KeyboardButton::Enter => VK_RETURN,
        gpui::KeyboardButton::Space => VK_SPACE,
    };
    // SAFETY: Reject a closed or recycled handle. Only the owning thread
    // can destroy this HWND. Deliver synchronously on that same thread.
    Some(Box::new(move || unsafe {
        let mut pid = 0;
        let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != std::process::id() || tid != GetCurrentThreadId() {
            return false;
        }
        let scan = MapVirtualKeyW(u32::from(key.0), MAPVK_VK_TO_VSC);
        // One repeat, scan code, previous state down and transition up.
        let flags = 0xc000_0001 | (scan << 16);
        let _ = SendMessageW(
            hwnd,
            WM_KEYUP,
            Some(WPARAM(usize::from(key.0))),
            Some(LPARAM(flags as isize)),
        );
        true
    }))
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn synth_mouse(
    window: &gpui::Window,
    cx: &gpui::App,
    action: super::SyntheticMouse,
    x: f64,
    y: f64,
) -> Option<Box<dyn FnOnce() -> bool>> {
    use gpui::{
        MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point, px,
    };

    // PostMessage(WM_LBUTTONDOWN) makes GPUI capture the real pointer but
    // does not press the physical button. Windows can then insert a buttonless
    // WM_MOUSEMOVE on repaint, which correctly cancels a real drag. Deliver
    // the entire synthetic gesture to GPUI without taking OS capture.
    let mut target = window.to_async(cx);
    let position = point(px(x as f32), px(y as f32));
    let mut dispatch = move |event| {
        target
            .update(|window, cx| window.dispatch_event(event, cx))
            .is_ok()
    };
    let handle = hwnd(window)?.0 as isize;
    let scale = window.scale_factor() as f64;
    let pos =
        LPARAM((((y * scale) as i32 & 0xffff) << 16 | ((x * scale) as i32 & 0xffff)) as isize);
    Some(Box::new(move || unsafe {
        let hwnd = HWND(handle as *mut _);
        let post = |msg, buttons| PostMessageW(Some(hwnd), msg, WPARAM(buttons), pos).is_ok();
        use super::SyntheticMouse;
        if !matches!(
            action,
            SyntheticMouse::DragStart | SyntheticMouse::DragMove | SyntheticMouse::DragEnd
        ) && !post(WM_MOUSEMOVE, 0)
        {
            return false;
        }
        match action {
            SyntheticMouse::Move => true,
            SyntheticMouse::Wheel(ticks) => {
                // WM_MOUSEWHEEL alone takes screen coordinates. GPUI converts
                // them back to client space before hit testing the viewport.
                let mut p = POINT {
                    x: (x * scale) as i32,
                    y: (y * scale) as i32,
                };
                if !ClientToScreen(hwnd, &mut p).as_bool()
                    || i16::try_from(p.x).is_err()
                    || i16::try_from(p.y).is_err()
                {
                    return false;
                }
                let screen = LPARAM((((p.y & 0xffff) << 16) | (p.x & 0xffff)) as isize);
                let delta = (i32::from(ticks) * WHEEL_DELTA as i32) as u16;
                PostMessageW(
                    Some(hwnd),
                    WM_MOUSEWHEEL,
                    WPARAM(usize::from(delta) << 16),
                    screen,
                )
                .is_ok()
            }
            SyntheticMouse::DragStart => dispatch(PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            })),
            SyntheticMouse::DragMove => dispatch(PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            })),
            SyntheticMouse::DragEnd => dispatch(PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
            })),
            SyntheticMouse::Click | SyntheticMouse::DoubleClick => {
                // GPUI counts consecutive down messages itself on Windows.
                let count = if action == SyntheticMouse::DoubleClick {
                    2
                } else {
                    1
                };
                (0..count).all(|_| post(WM_LBUTTONDOWN, 1) && post(WM_LBUTTONUP, 0))
            }
            SyntheticMouse::RightClick => post(WM_RBUTTONDOWN, 2) && post(WM_RBUTTONUP, 0),
        }
    }))
}

/// Win32 drag fallback (`gpui_platform_windows` 0.3.0 does not implement `start_window_move`).
pub(crate) fn begin_window_drag(window: &gpui::Window) {
    if let Some(hwnd) = hwnd(window) {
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

fn fit_maximized_to_work_area(hwnd: HWND) {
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

fn mark_taskbar_fullscreen(hwnd: HWND, fullscreen: bool) {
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
            let key = h.0 as isize;
            if let Some(st) = WIN_WINDOW_STATES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&key)
            {
                st.restore_maximized = false;
            }
        }
        window.toggle_fullscreen();
        return;
    }
    if let Some(hwnd) = hwnd(window) {
        unsafe {
            let cmd = if IsZoomed(hwnd).as_bool() || window.is_maximized() {
                SW_RESTORE
            } else {
                SW_MAXIMIZE
            };
            // This HWND is owned by the current GPUI thread.  The asynchronous
            // variant lets the host commit its new outer rectangle while the
            // independent video underlay is still at the old client bounds,
            // producing the first-frame split seen on maximize and restore.
            // Apply the state transition synchronously so WM_WINDOWPOSCHANGING
            // can pre-position the underlay before DWM exposes the new host.
            let _ = ShowWindow(hwnd, cmd);
        }
    }
}

pub(crate) fn toggle_fullscreen(window: &gpui::Window, _always_on_top: bool) {
    if !window.is_fullscreen()
        && let Some(hwnd) = hwnd(window)
        && unsafe { IsZoomed(hwnd).as_bool() }
    {
        let key = hwnd.0 as isize;
        if let Some(st) = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&key)
        {
            st.restore_maximized = true;
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    window.toggle_fullscreen();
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
        let key = h.0 as isize;
        if let Some(st) = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&key)
        {
            st.restore_maximized = false;
        }
    }
    window.toggle_fullscreen();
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
pub(crate) fn sync_window_aspect_lock(
    window: &gpui::Window,
    lock: Option<super::WindowAspectLock>,
) {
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
    if !super::valid_window_bounds_request(window.is_fullscreen(), x, y, w, h) {
        return None;
    }
    let handle = hwnd(window)?.0 as isize;
    let fallback_scale = window.scale_factor().max(0.5);
    Some(Box::new(move || unsafe {
        let hwnd = HWND(handle as *mut _);
        if !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() {
            return;
        }
        let busy = WIN_WINDOW_STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&handle)
            .is_some_and(|st| st.is_fullscreen || st.live_resize);
        if busy {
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
        let (wx, wy, ww, wh) = super::win32_outer_rect_for_client(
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
    let key = hwnd.0 as isize;
    let restore_maximized = {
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
    };
    if fullscreen {
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE);
            if (style & WS_MAXIMIZE.0 as i32) != 0 {
                let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !(WS_MAXIMIZE.0 as i32));
            }
        }
        mark_taskbar_fullscreen(hwnd, true);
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
            unsafe {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
        }
    }
}

pub(crate) fn titlebar_double_click(window: &gpui::Window) {
    toggle_maximize(window);
}

/// Captures the visible client rectangle of this window, including both
/// DComp targets (GPUI's top-level HWND and Iris's underlay HWND). The window
/// must be unobscured and on-screen; unlike GDI window capture this also sees
/// `WS_EX_NOREDIRECTIONBITMAP` composition surfaces.
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn snapshot_window(window: &gpui::Window, path: &Path) -> anyhow::Result<()> {
    use windows::Win32::Graphics::Gdi::*;
    let hwnd = hwnd(window).ok_or_else(|| anyhow::anyhow!("missing HWND"))?;
    unsafe {
        let rect =
            client_screen_rect(hwnd).ok_or_else(|| anyhow::anyhow!("missing client bounds"))?;
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        anyhow::ensure!(w > 0 && h > 0, "window is not visible");
        let screen = GetDC(None);
        anyhow::ensure!(!screen.0.is_null(), "GetDC failed");
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        if memory.0.is_null() || bitmap.0.is_null() {
            if !bitmap.0.is_null() {
                let _ = DeleteObject(bitmap.into());
            }
            if !memory.0.is_null() {
                let _ = DeleteDC(memory);
            }
            ReleaseDC(None, screen);
            anyhow::bail!("creating screenshot bitmap failed");
        }
        let old = SelectObject(memory, bitmap.into());
        let copied = BitBlt(
            memory,
            0,
            0,
            w,
            h,
            Some(screen),
            rect.left,
            rect.top,
            SRCCOPY | CAPTUREBLT,
        );
        SelectObject(memory, old);
        let mut pixels = vec![0u8; w as usize * h as usize * 4];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = if copied.is_ok() {
            GetDIBits(
                screen,
                bitmap,
                0,
                h as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        copied?;
        anyhow::ensure!(rows == h, "GetDIBits failed");
        for p in pixels.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        {
            // A debug-build PNG filter pass can outlast an animation frame.
            // The harness discards these files after sampling the pixels.
            let file = std::io::BufWriter::new(std::fs::File::create(path)?);
            let mut encoder = png::Encoder::new(file, w as u32, h as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::NoCompression);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&pixels)?;
            writer.finish()?;
        } else {
            image::save_buffer(path, &pixels, w as u32, h as u32, image::ColorType::Rgba8)?;
        }
    }
    Ok(())
}

/// Same-user named pipes for the debug control channel and the
/// single-instance file handoff.
pub(crate) mod pipe {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    #[cfg(any(debug_assertions, feature = "devtools"))]
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // Conversion APIs allocate with LocalAlloc, not Rust's allocator.
    struct LocalAllocation(*mut c_void);

    impl Drop for LocalAllocation {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    /// The current process token's user SID in string form (`S-1-5-...`).
    pub(crate) fn current_user_sid() -> io::Result<String> {
        unsafe {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut needed = 0;
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                std::ptr::null_mut(),
                0,
                &mut needed,
            );
            if needed == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut info = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
            if GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                info.as_mut_ptr().cast(),
                needed,
                &mut needed,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let user = &*info.as_ptr().cast::<TOKEN_USER>();
            let mut sid = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _sid_owner = LocalAllocation(sid.cast());
            let mut length = 0;
            while *sid.add(length) != 0 {
                length += 1;
            }
            String::from_utf16(std::slice::from_raw_parts(sid, length))
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        }
    }

    /// Creates the first and only instance of an inbound, local-only byte pipe
    /// whose protected DACL grants access to the current token's user alone.
    /// `name` is NUL-terminated UTF-16.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(crate) fn create_inbound(name: &[u16], in_buffer: u32) -> io::Result<File> {
        create(name, PIPE_ACCESS_INBOUND, 0, in_buffer)
    }

    pub(crate) fn create_duplex(name: &[u16], in_buffer: u32) -> io::Result<File> {
        create(name, PIPE_ACCESS_DUPLEX, 4096, in_buffer)
    }

    fn create(name: &[u16], access: u32, out_buffer: u32, in_buffer: u32) -> io::Result<File> {
        debug_assert_eq!(name.last(), Some(&0));
        let sid = current_user_sid()?;
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        unsafe {
            let mut descriptor = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let _descriptor_owner = LocalAllocation(descriptor);
            let security = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let pipe = CreateNamedPipeW(
                name.as_ptr(),
                access | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                out_buffer,
                in_buffer,
                0,
                &security,
            );
            if pipe == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from_raw_handle(pipe))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_thumbnail_wic, smtc_playback_rate, timeline_ticks};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, mpsc};

    #[test]
    fn invalid_video_host_cannot_register_a_subclass_or_position_a_popup() {
        let missing = super::HWND::default();
        assert!(super::install_window_subclass(missing, 1., false).is_err());
        assert!(!super::WIN_WINDOW_STATES.lock().unwrap().contains_key(&0));
        assert!(super::sync_video_underlay(missing, missing).is_err());
    }

    #[test]
    fn underlay_frame_request_is_idempotent_until_the_presented_frame_consumes_it() {
        let key = isize::MAX - 0x4952;
        let top = super::HWND(key as *mut _);
        {
            let mut states = super::WIN_WINDOW_STATES.lock().unwrap();
            assert!(
                states
                    .insert(
                        key,
                        super::WinWindowState {
                            prev_wndproc: None,
                            prev_wndproc_raw: 0,
                            scale_factor: 1.,
                            is_fullscreen: false,
                            restore_maximized: false,
                            live_resize: false,
                            aspect_lock: None,
                            underlay_hwnd: None,
                            underlay_cover: Arc::new(AtomicBool::new(false)),
                            underlay_frame_ready: Arc::new(AtomicBool::new(false)),
                            underlay_ready_armed: false,
                            underlay_generation: Arc::new(AtomicU64::new(0)),
                            underlay_ready_generation: Arc::new(AtomicU64::new(0)),
                            underlay_wake: None,
                            underlay_sync_timer_id: 1,
                            underlay_sync_needed: false,
                            host_was_cloaked: false,
                            desktop_return_pending: false,
                            touch_zoom: None,
                        },
                    )
                    .is_none()
            );
        }
        assert!(super::mark_underlay_sync_needed(top));
        assert!(!super::mark_underlay_sync_needed(top));
        super::clear_underlay_sync_needed(top);
        assert!(
            super::WIN_WINDOW_STATES
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|state| !state.underlay_sync_needed)
        );
        super::WIN_WINDOW_STATES.lock().unwrap().remove(&key);
    }

    #[test]
    fn pure_window_translation_does_not_start_a_video_handoff() {
        let moved = super::WINDOWPOS {
            flags: super::SWP_NOSIZE,
            ..Default::default()
        };
        assert!(super::is_pure_window_move(&moved));

        let resized = super::WINDOWPOS {
            flags: Default::default(),
            ..Default::default()
        };
        assert!(!super::is_pure_window_move(&resized));

        let stationary = super::WINDOWPOS {
            flags: super::SWP_NOSIZE | super::SWP_NOMOVE,
            ..Default::default()
        };
        assert!(!super::is_pure_window_move(&stationary));
    }

    #[test]
    fn desktop_return_reveals_a_hidden_underlay_without_waiting_for_geometry() {
        assert!(super::timer_needs_underlay_reveal(true, false));
        assert!(!super::timer_needs_underlay_reveal(true, true));
        assert!(!super::timer_needs_underlay_reveal(false, false));

        let key = isize::MAX - 0x4955;
        let top = super::HWND(key as *mut _);
        {
            let mut states = super::WIN_WINDOW_STATES.lock().unwrap();
            states.insert(
                key,
                super::WinWindowState {
                    prev_wndproc: None,
                    prev_wndproc_raw: 0,
                    scale_factor: 1.,
                    is_fullscreen: false,
                    restore_maximized: false,
                    live_resize: false,
                    aspect_lock: None,
                    underlay_hwnd: None,
                    underlay_cover: Arc::new(AtomicBool::new(false)),
                    underlay_frame_ready: Arc::new(AtomicBool::new(false)),
                    underlay_ready_armed: false,
                    underlay_generation: Arc::new(AtomicU64::new(0)),
                    underlay_ready_generation: Arc::new(AtomicU64::new(0)),
                    underlay_wake: None,
                    underlay_sync_timer_id: 1,
                    underlay_sync_needed: false,
                    host_was_cloaked: false,
                    desktop_return_pending: false,
                    touch_zoom: None,
                },
            );
        }
        super::update_host_cloak_state(top, true);
        assert!(
            super::WIN_WINDOW_STATES
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|state| state.host_was_cloaked && !state.desktop_return_pending)
        );
        super::update_host_cloak_state(top, false);
        assert!(
            super::WIN_WINDOW_STATES
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|state| !state.host_was_cloaked && state.desktop_return_pending)
        );
        super::clear_desktop_return_pending(top);
        assert!(!super::desktop_return_pending(top));
        super::WIN_WINDOW_STATES.lock().unwrap().remove(&key);
    }

    #[test]
    fn underlay_cover_keeps_the_popup_backdrop_and_wakes_the_renderer() {
        let key = isize::MAX - 0x4953;
        let top = super::HWND(key as *mut _);
        let cover = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (wake, rx) = mpsc::sync_channel(1);
        {
            let mut states = super::WIN_WINDOW_STATES.lock().unwrap();
            states.insert(
                key,
                super::WinWindowState {
                    prev_wndproc: None,
                    prev_wndproc_raw: 0,
                    scale_factor: 1.,
                    is_fullscreen: false,
                    restore_maximized: false,
                    live_resize: false,
                    aspect_lock: None,
                    underlay_hwnd: None,
                    underlay_cover: cover.clone(),
                    underlay_frame_ready: Arc::new(AtomicBool::new(false)),
                    underlay_ready_armed: false,
                    underlay_generation: Arc::new(AtomicU64::new(0)),
                    underlay_ready_generation: Arc::new(AtomicU64::new(0)),
                    underlay_wake: Some(wake),
                    underlay_sync_timer_id: 1,
                    underlay_sync_needed: false,
                    host_was_cloaked: false,
                    desktop_return_pending: false,
                    touch_zoom: None,
                },
            );
        }
        super::set_underlay_cover(top, true);
        assert!(cover.load(Ordering::Acquire));
        assert!(rx.try_recv().is_ok());
        super::set_underlay_cover(top, false);
        assert!(!cover.load(Ordering::Acquire));
        super::WIN_WINDOW_STATES.lock().unwrap().remove(&key);
    }

    #[test]
    fn logical_frame_handoff_covers_registered_underlay_until_present() {
        let key = isize::MAX - 0x4954;
        let top = super::HWND(key as *mut _);
        let cover = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (wake, rx) = mpsc::sync_channel(1);
        {
            let mut states = super::WIN_WINDOW_STATES.lock().unwrap();
            states.insert(
                key,
                super::WinWindowState {
                    prev_wndproc: None,
                    prev_wndproc_raw: 0,
                    scale_factor: 1.,
                    is_fullscreen: false,
                    restore_maximized: false,
                    live_resize: false,
                    aspect_lock: None,
                    underlay_hwnd: Some(key - 1),
                    underlay_cover: cover.clone(),
                    underlay_frame_ready: Arc::new(AtomicBool::new(false)),
                    underlay_ready_armed: false,
                    underlay_generation: Arc::new(AtomicU64::new(0)),
                    underlay_ready_generation: Arc::new(AtomicU64::new(0)),
                    underlay_wake: Some(wake),
                    underlay_sync_timer_id: 1,
                    underlay_sync_needed: false,
                    host_was_cloaked: false,
                    desktop_return_pending: false,
                    touch_zoom: None,
                },
            );
        }

        assert!(super::begin_underlay_frame(top));
        assert!(cover.load(Ordering::Acquire));
        assert!(rx.try_recv().is_ok());
        // A native resize can wake the worker before GPUI presents the matching
        // shell frame. It must not be eligible to reveal that early render.
        assert!(super::underlay_handoff_generation(top).is_none());
        super::arm_underlay_ready(top);
        assert_eq!(super::underlay_handoff_generation(top), Some(1));
        assert!(!super::begin_underlay_frame(top));
        super::clear_underlay_sync_needed(top);
        assert!(cover.load(Ordering::Acquire));
        super::set_underlay_cover(top, false);
        assert!(!cover.load(Ordering::Acquire));
        super::WIN_WINDOW_STATES.lock().unwrap().remove(&key);
    }

    #[test]
    fn idle_and_photo_updates_do_not_activate_windows_media_controls() {
        let mut bridge = super::MediaKeyBridge {
            controls: super::LazyCell::new(Box::new(|| None)),
        };
        bridge.update_now_playing(None);
        assert!(super::LazyCell::get(&bridge.controls).is_none());
        bridge.update_now_playing(Some(super::NowPlaying {
            title: "clip".into(),
            is_video: true,
            state: &iris_core::player::PlaybackState::default(),
        }));
        assert!(matches!(super::LazyCell::get(&bridge.controls), Some(None)));
    }

    #[test]
    fn smtc_playback_rate_rejects_non_positive_and_non_finite_speeds() {
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.5] {
            assert_eq!(smtc_playback_rate(invalid), 1.0);
        }
        assert_eq!(smtc_playback_rate(0.5), 0.5);
        assert_eq!(smtc_playback_rate(1.25), 1.25);
        assert_eq!(smtc_playback_rate(2.0), 2.0);
    }

    #[test]
    fn timeline_uses_nonnegative_hundred_nanosecond_ticks() {
        assert_eq!(timeline_ticks(1.234_567_8), 12_345_678);
        for unknown in [f64::NAN, f64::INFINITY, -1.] {
            assert_eq!(timeline_ticks(unknown), 0);
        }
        assert_eq!(timeline_ticks(f64::MAX), i64::MAX);
    }

    #[test]
    fn wic_thumbnail_decoder_respects_exif_orientations_and_bgra_channels() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-media/photo");
        let o1 = root.join("exif/exif-o1.jpg");
        if !o1.is_file() {
            return;
        }
        let img_o1 = decode_thumbnail_wic(&o1, 160).expect("WIC decode exif-o1.jpg");
        let sz_o1 = img_o1.size(0);
        assert_eq!(
            (i32::from(sz_o1.width), i32::from(sz_o1.height)),
            (160, 107)
        );

        let img_o3 =
            decode_thumbnail_wic(&root.join("exif/exif-o3.jpg"), 160).expect("WIC decode exif-o3");
        let sz_o3 = img_o3.size(0);
        assert_eq!(
            (i32::from(sz_o3.width), i32::from(sz_o3.height)),
            (160, 107)
        );

        // EXIF orientations 6 (90° CW) and 8 (270° CW) must transpose 3000×2000 -> 107×160.
        for name in ["exif/exif-o6.jpg", "exif/exif-o8.jpg"] {
            let img = decode_thumbnail_wic(&root.join(name), 160).expect(name);
            let sz = img.size(0);
            assert_eq!(
                (i32::from(sz.width), i32::from(sz.height)),
                (107, 160),
                "unexpected oriented size for {name}"
            );
        }

        // Verify straight BGRA channel layout on pure sRGB red PNG (B≈0, G≈0, R≈255, A=255).
        let red_png = root.join("icc/red-srgb.png");
        if red_png.is_file() {
            let red = decode_thumbnail_wic(&red_png, 64).expect("WIC decode red-srgb.png");
            let bytes = red.as_bytes(0).expect("frame 0 bytes");
            assert!(
                bytes[0] < 5 && bytes[1] < 5 && bytes[2] > 250 && bytes[3] == 255,
                "expected BGRA pure red [0,0,255,255], got {:?}",
                &bytes[..4]
            );
        }

        // HEIC: succeeds with oriented dimensions when system HEIF WIC codec is present, or returns None cleanly.
        let heic_o6 = root.join("exif/heic-o6.heic");
        if heic_o6.is_file()
            && let Some(heic_img) = decode_thumbnail_wic(&heic_o6, 160)
        {
            let sz = heic_img.size(0);
            assert!(i32::from(sz.width) > 0 && i32::from(sz.height) > 0);
        }
    }

    #[test]
    fn clear_os_recent_documents_handles_default_and_mta_threads_without_panicking() {
        // Default test thread (no prior COM apartment or STA).
        super::clear_os_recent_documents();

        // Dedicated MTA thread exercises the `RPC_E_CHANGED_MODE` path without disturbing
        // the existing apartment.
        let handle = std::thread::Builder::new()
            .name("test-mta-jump-list".into())
            .spawn(|| {
                use windows::Win32::System::Com::{
                    COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
                };
                let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                super::clear_os_recent_documents();
                if hr.is_ok() {
                    unsafe { CoUninitialize() };
                }
            })
            .expect("spawn MTA test thread");
        handle.join().expect("MTA test thread completed cleanly");
    }

    #[test]
    fn accent_policy_abi_layout_matches_win32_wca_accent_policy() {
        assert_eq!(std::mem::size_of::<super::AccentPolicy>(), 16);
        assert_eq!(
            std::mem::size_of::<super::WindowCompositionAttribData>(),
            std::mem::size_of::<usize>() * 3
        );
    }
}
