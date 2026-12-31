//! Per-platform window creation. All controls use the same GPUI tree.
#[cfg(all(feature = "devtools", target_os = "macos"))]
pub(crate) mod macos_input;
#[cfg(all(feature = "devtools", target_os = "macos"))]
pub(crate) mod macos_probe;
#[cfg(all(feature = "devtools", target_os = "macos"))]
pub(crate) mod macos_sample;

pub(crate) mod console;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod credentials;
pub(crate) mod file_associations;
#[cfg(target_os = "macos")]
mod macos_surface;
pub(crate) mod media_keys;
pub(crate) mod pdf;
pub(crate) mod photo_actions;
mod video;
pub(crate) mod window_placement;
pub(crate) use video::Video;

/// Match the platform which sets GPUI's click_count. Called on mouse up
/// on the main thread, so changes to system preferences apply immediately.
pub(crate) fn double_click_interval() -> std::time::Duration {
    use std::time::Duration;
    #[cfg(target_os = "macos")]
    {
        use objc::{class, msg_send, sel, sel_impl};
        // SAFETY: NSEvent's class method has no arguments and returns NSTimeInterval.
        let seconds: f64 = unsafe { msg_send![class!(NSEvent), doubleClickInterval] };
        Duration::try_from_secs_f64(seconds).unwrap_or(Duration::from_millis(500))
    }
    #[cfg(target_os = "windows")]
    {
        // SAFETY: GetDoubleClickTime has no arguments or ownership requirements.
        let millis =
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
        Duration::from_millis(u64::from(millis))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        // gpui_platform_linux 0.3 uses this interval in both X11 and Wayland.
        Duration::from_millis(400)
    }
}

#[cfg(not(target_os = "windows"))]
fn utc_time() -> (u32, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let day = secs % 86_400;
    (
        (day / 3600) as u32,
        ((day % 3600) / 60) as u32,
        (day % 60) as u32,
    )
}

/// Hour, minute, and second in the system time zone using platform APIs with
/// zero extra crate dependencies (`NSCalendar` on macOS, `GetLocalTime` on
/// Windows, POSIX `localtime_r` on Linux/other Unix).
pub(crate) fn local_time() -> (u32, u32, u32) {
    #[cfg(target_os = "macos")]
    {
        use objc::{class, msg_send, rc::autoreleasepool, runtime::Object, sel, sel_impl};
        // kCFCalendarUnitHour | kCFCalendarUnitMinute | kCFCalendarUnitSecond
        const UNITS: usize = (1 << 5) | (1 << 6) | (1 << 7);
        autoreleasepool(|| {
            // SAFETY: Foundation class methods return valid objects or null;
            // `components:fromDate:` accepts NSUInteger and NSDate* and its
            // hour/minute/second getters return NSInteger.
            unsafe {
                let cal: *mut Object = msg_send![class!(NSCalendar), currentCalendar];
                let date: *mut Object = msg_send![class!(NSDate), date];
                if cal.is_null() || date.is_null() {
                    return utc_time();
                }
                let comps: *mut Object = msg_send![cal, components: UNITS fromDate: date];
                if comps.is_null() {
                    return utc_time();
                }
                let hour: isize = msg_send![comps, hour];
                let minute: isize = msg_send![comps, minute];
                let second: isize = msg_send![comps, second];
                (
                    hour.clamp(0, 23) as u32,
                    minute.clamp(0, 59) as u32,
                    second.clamp(0, 59) as u32,
                )
            }
        })
    }
    #[cfg(windows)]
    {
        // Layout-matching FFI output struct populated by GetLocalTime.
        #[allow(dead_code)]
        #[repr(C)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTime);
        }
        let mut st = SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        // SAFETY: `GetLocalTime` is provided by kernel32 and writes a valid
        // `SYSTEMTIME` value into the non-null stack buffer `st`.
        unsafe { GetLocalTime(&mut st) };
        (
            u32::from(st.hour).min(23),
            u32::from(st.minute).min(59),
            u32::from(st.second).min(59),
        )
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // Layout-matching FFI output struct populated by POSIX localtime_r.
        #[allow(dead_code)]
        #[repr(C)]
        struct Tm {
            tm_sec: i32,
            tm_min: i32,
            tm_hour: i32,
            tm_mday: i32,
            tm_mon: i32,
            tm_year: i32,
            tm_wday: i32,
            tm_yday: i32,
            tm_isdst: i32,
            tm_gmtoff: isize,
            tm_zone: *const u8,
        }
        unsafe extern "C" {
            fn time(tloc: *mut i64) -> i64;
            fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
        }
        let mut tm = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: std::ptr::null(),
        };
        // SAFETY: `time` accepts a null pointer and returns epoch seconds;
        // `localtime_r` writes into the stack-allocated `Tm` and returns null on error.
        let ok = unsafe {
            let now = time(std::ptr::null_mut());
            !localtime_r(&now, &mut tm).is_null()
        };
        if ok {
            (
                tm.tm_hour.clamp(0, 23) as u32,
                tm.tm_min.clamp(0, 59) as u32,
                tm.tm_sec.clamp(0, 59) as u32,
            )
        } else {
            utc_time()
        }
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        utc_time()
    }
}

#[cfg(feature = "devtools")]
pub(crate) fn simulate(mode: &str) -> bool {
    std::env::var_os("IRIS_PROBE_OUTPUT").as_deref() == Some(std::ffi::OsStr::new(mode))
}

#[cfg(feature = "devtools")]
pub(crate) fn probe_display(
    window: &mut gpui::Window,
    cx: &gpui::App,
) -> Result<bool, &'static str> {
    if !window.is_visible() || window.display(cx).is_none() {
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    {
        // AccessKit may need another paint after the first native query.
        if !macos_probe::inspect(window, "settings", Some("设置"))? {
            window.refresh();
            return Ok(false);
        }
        println!("iris-probe: backend macos native");
    }
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(target_os = "linux")]
        let session = match cx.compositor_name() {
            "X11" => "linux-x11",
            "Wayland" => "linux-wayland",
            _ => return Err("no native Linux compositor"),
        };
        #[cfg(target_os = "windows")]
        let session = "windows";
        let specs = window.gpu_specs().ok_or("no graphics device")?;
        let device = if specs.is_software_emulated {
            "software"
        } else {
            "hardware"
        };
        println!("iris-probe: backend {session} {device}");
    }
    Ok(true)
}

#[cfg(feature = "devtools")]
pub(crate) fn probe_key(
    name: &str,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> Result<(), &'static str> {
    use gpui::{KeyUpEvent, Keystroke, PlatformInput};
    let key =
        Keystroke::parse_with_os(name, cx.platform_info().os).map_err(|_| "invalid test key")?;
    window.dispatch_keystroke(key.clone(), cx);
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: key }), cx);
    Ok(())
}

use gpui::{Application, TitlebarOptions, WindowOptions, px, size};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::rc::Rc;

pub fn application() -> Result<Application, &'static str> {
    #[cfg(target_os = "macos")]
    let platform = Rc::new(gpui_platform_macos::MacPlatform::new(false));
    #[cfg(target_os = "windows")]
    let platform = Rc::new(
        gpui_platform_windows::WindowsPlatform::new(false)
            .map_err(|_| "could not open the Windows graphics backend")?,
    );
    #[cfg(target_os = "linux")]
    let platform = {
        use std::env::var_os;
        if var_os("GPUI_HEADLESS").is_some()
            || ["WAYLAND_DISPLAY", "DISPLAY"]
                .iter()
                .all(|v| var_os(v).is_none_or(|s| s.is_empty()))
        {
            return Err("no Wayland or X11 display available");
        }
        gpui_platform_linux::current_platform(false)
    };
    let fonts = gpui::Platform::text_system(&*platform);
    let app = Application::with_platform(platform);
    photo_actions::capture::attach_fonts(&app.text_system(), &fonts);
    Ok(app)
}

pub const IS_MACOS: bool = cfg!(target_os = "macos");

/// Windows removes its caption for a transparent title bar, so Iris draws the
/// window buttons. macOS keeps its lights and Linux keeps its decorations.
pub const DRAWS_CAPTION: bool = cfg!(target_os = "windows");

pub const TITLE_INSET: f32 = if cfg!(target_os = "macos") {
    86.0
} else {
    12.0
};

#[cfg(feature = "devtools")]
pub(crate) fn capture_window_png(
    window: &gpui::Window,
    path: &std::path::Path,
) -> Result<std::sync::mpsc::Receiver<Result<(), &'static str>>, &'static str> {
    #[cfg(target_os = "macos")]
    {
        macos_sample::capture_png(window, path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, path);
        Err("own-window PNG snapshot is only supported on macOS")
    }
}

// On Windows GPUI creates AccessKit after constructing the HWND. If the
// thread becomes active before the window is foreground, UIA can miss its
// only focus transition. Show without activating, then ask Windows once
// after the adapter has been installed. Respect foreground restrictions.
#[cfg(windows)]
pub(crate) fn request_foreground(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;

    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(native) = handle.as_raw()
    {
        // SAFETY: This call uses the live GPUI window's borrowed HWND on
        // its owner thread. No handle escapes and no input is synthesized.
        unsafe { SetForegroundWindow(native.hwnd.get() as _) };
    }
}

pub fn options(cx: &gpui::App) -> WindowOptions {
    WindowOptions {
        focus: !cfg!(windows),
        window_bounds: Some(gpui::WindowBounds::centered(
            None,
            size(px(960.), px(630.)),
            cx,
        )),
        window_min_size: Some(size(px(430.), px(280.))),
        app_id: Some("io.github.alpenl.iris.next.dev".to_owned()),
        titlebar: Some(TitlebarOptions {
            title: Some("Iris Next".into()),
            appears_transparent: IS_MACOS || DRAWS_CAPTION,
            traffic_light_position: None,
        }),
        // The title bar moves the window itself. AppKit would otherwise drag
        // from the pin light and hold back clicks on the buttons.
        app_owns_titlebar_drag: true,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_time_returns_valid_clock_components() {
        let (h, m, s) = super::local_time();
        assert!(h < 24 && m < 60 && s < 60, "invalid time {h}:{m}:{s}");
    }
}
