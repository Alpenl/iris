//! Small native window, power, media-key and thumbnail helpers,
//! isolated by operating system.

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod document_pdf;
mod file_associations;
mod photo;
pub(crate) mod photo_transfer;
mod preview;
pub(crate) mod thumbnails;
mod trash;
pub(crate) use photo::{
    Charge as PhotoCharge, PhotoAllocError, PhotoPixels, decode_photo, decode_photo_bytes,
    forecast_bytes as photo_forecast_bytes, photo_from_rgba, try_photo_from_rgba,
};
pub(crate) use preview::{PreviewInfo, decode_preview};
pub(crate) use trash::{TrashError, capture_and_trash_local_photo};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::trackpad_phase;
#[cfg(target_os = "macos")]
pub(crate) const WEB_WINDOW: Option<fn(&url::Url)> = Some(macos::open_web_window);
#[cfg(not(target_os = "macos"))]
pub(crate) const WEB_WINDOW: Option<fn(&url::Url)> = None;
pub(crate) const UNPHASED_SCROLL_TAIL: bool = cfg!(target_os = "macos");
#[cfg(not(target_os = "macos"))]
pub(crate) fn trackpad_phase(phase: gpui::TouchPhase) -> (gpui::TouchPhase, f64) {
    (phase, 1.)
}
#[cfg(target_os = "windows")]
mod windows;

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyntheticMouse {
    Move,
    /// Signed vertical wheel notches. Positive values scroll up.
    Wheel(i16),
    Click,
    ToggleClick,
    ShiftClick,
    DoubleClick,
    RightClick,
    DragStart,
    DragMove,
    DragEnd,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) use document_pdf::render_pdf_page;

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) fn render_pdf_page(
    path: &std::path::Path,
    page_index: usize,
) -> anyhow::Result<(usize, std::sync::Arc<gpui::RenderImage>)> {
    let _ = (path, page_index);
    anyhow::bail!("Native PDF rendering is not available on this platform")
}

pub(crate) use file_associations::{
    FileAssociationStatus, FileAssociationSupport, file_association_status,
    file_association_support, open_default_apps_settings, register_file_associations,
    unregister_file_associations,
};

#[cfg(not(target_os = "macos"))]
pub(crate) fn prompt_for_save_path(
    cx: &gpui::App,
    directory: &std::path::Path,
    suggested_name: &'static str,
) -> futures::channel::oneshot::Receiver<anyhow::Result<Option<std::path::PathBuf>>> {
    cx.prompt_for_new_path(directory, Some(suggested_name))
}

/// Prepares a main-thread closure that moves a native window to the requested display while
/// preserving its current presentation. Run outside GPUI's `App`/`Window` borrow on
/// `foreground_executor` so synchronous Win32 `WM_MOVE`/`WM_SIZE`/`WM_DPICHANGED` callbacks never
/// re-enter GPUI. Windows uses this for display-targeted fullscreen controls; other platforms keep
/// their existing fullscreen behavior and return `None`.
pub(crate) fn prepare_move_window_to_display(
    window: &gpui::Window,
    display_id: gpui::DisplayId,
    always_on_top: bool,
) -> Option<Box<dyn FnOnce() -> bool>> {
    #[cfg(target_os = "windows")]
    {
        windows::prepare_move_window_to_display(window, display_id, always_on_top)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, display_id, always_on_top);
        None
    }
}

/// Enters fullscreen directly on `display_id` while keeping the pre-fullscreen restore bounds,
/// display, and maximized flag anchored on the window's original monitor. Windows uses this for
/// display-targeted fullscreen controls (`F11`/`F12`); other platforms return `false`.
pub(crate) fn enter_fullscreen_on_display(
    window: &gpui::Window,
    display_id: gpui::DisplayId,
    always_on_top: bool,
) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::enter_fullscreen_on_display(window, display_id, always_on_top)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, display_id, always_on_top);
        false
    }
}

#[cfg(target_os = "macos")]
use macos::sync_window_appearance_with_border;
#[cfg(target_os = "macos")]
pub(crate) use macos::{
    MediaKeyBridge, SleepPreventer, begin_window_drag, exit_fullscreen_unmaximized,
    hide_window_for_close, is_cursor_inside_window, is_window_resizing, mark_app_menus_dirty,
    next_traffic_light_slot, prepare_set_window_bounds, prompt_for_save_path, set_always_on_top,
    set_cursor_hidden, set_desktop_background, sync_app_menus, sync_fullscreen_shell,
    sync_pin_hover, sync_traffic_lights, sync_window_appearance, sync_window_aspect_lock,
    sync_window_icon, titlebar_double_click, toggle_fullscreen, toggle_maximize,
};
#[cfg(any(debug_assertions, feature = "devtools"))]
#[cfg(target_os = "macos")]
pub(crate) use macos::{
    snapshot_backend, snapshot_window, synth_key_up, synth_mouse, window_visibility,
};
#[cfg(target_os = "windows")]
use windows::sync_window_appearance_with_border;
#[cfg(target_os = "windows")]
pub(crate) use windows::{
    MediaKeyBridge, SleepPreventer, WinVideoHost, begin_window_drag, exit_fullscreen_unmaximized,
    hide_window_for_close, is_cursor_inside_window, is_window_resizing, mark_app_menus_dirty,
    next_traffic_light_slot, pipe, prepare_set_window_bounds, set_always_on_top, set_cursor_hidden,
    set_desktop_background, sync_app_menus, sync_fullscreen_shell, sync_pin_hover,
    sync_traffic_lights, sync_window_appearance, sync_window_aspect_lock, sync_window_icon,
    titlebar_double_click, toggle_fullscreen, toggle_maximize, touchscreen_pinches,
};

/// Win11 `DWMWA_BORDER_COLOR` sentinel suppressing the 1px window frame border (fullscreen).
pub(crate) const DWM_BORDER_COLOR_NONE: u32 = 0xFFFF_FFFE;
/// Win11 `DWMWA_BORDER_COLOR` sentinel restoring the OS default border color.
pub(crate) const DWM_BORDER_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;

#[inline]
fn blend_rgba_over(fg: gpui::Rgba, bg: [f32; 3]) -> [f32; 3] {
    let a = fg.a.clamp(0.0, 1.0);
    [
        fg.r.clamp(0.0, 1.0) * a + bg[0] * (1.0 - a),
        fg.g.clamp(0.0, 1.0) * a + bg[1] * (1.0 - a),
        fg.b.clamp(0.0, 1.0) * a + bg[2] * (1.0 - a),
    ]
}

/// Resolves the Win32 `COLORREF` (`0x00BBGGRR`) for a window's 1px DWM frame border
/// from [`crate::theme::ThemeTokens`].
///
/// Fullscreen windows use [`DWM_BORDER_COLOR_NONE`] so monitor edges stay borderless.
/// Windowed surfaces composite `line_strong` (falling back to `line` if transparent)
/// over `panel` / `window_bg`, giving overlapping dark/OLED windows a crisp 1px boundary.
pub(crate) fn resolve_window_border_colorref(
    tokens: &crate::theme::ThemeTokens,
    fullscreen: bool,
) -> u32 {
    if fullscreen {
        return DWM_BORDER_COLOR_NONE;
    }
    let base = [
        tokens.window_bg.r.clamp(0.0, 1.0),
        tokens.window_bg.g.clamp(0.0, 1.0),
        tokens.window_bg.b.clamp(0.0, 1.0),
    ];
    let surface = blend_rgba_over(tokens.panel, base);
    let stroke = if tokens.line_strong.a > 0.0 {
        tokens.line_strong
    } else if tokens.line.a > 0.0 {
        tokens.line
    } else {
        return DWM_BORDER_COLOR_DEFAULT;
    };
    let rgb = blend_rgba_over(stroke, surface);
    let r = (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u32;
    (b << 16) | (g << 8) | r
}

/// Cached OS window polarity + DWM border state so windows re-sync native appearance
/// across dark/light flips, same-polarity theme switches (e.g. Graphite <-> OLED), and
/// fullscreen transitions without redundant syscalls per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowAppearanceState {
    pub(crate) dark: bool,
    pub(crate) border_colorref: u32,
    pub(crate) native_border: bool,
}

pub(crate) fn sync_window_appearance_for_tokens(
    window: &gpui::Window,
    tokens: &crate::theme::ThemeTokens,
    cached: &mut Option<WindowAppearanceState>,
    cx: &gpui::App,
) -> bool {
    let dark = tokens.is_dark();
    let border_colorref = resolve_window_border_colorref(tokens, window.is_fullscreen());
    if let Some(prev) = *cached
        && prev.dark == dark
        && prev.border_colorref == border_colorref
    {
        return prev.native_border;
    }
    let native_border = sync_window_appearance_with_border(window, dark, border_colorref, cx);
    *cached = Some(WindowAppearanceState {
        dark,
        border_colorref,
        native_border,
    });
    native_border
}
#[cfg(any(debug_assertions, feature = "devtools"))]
#[cfg(target_os = "windows")]
pub(crate) use windows::{synth_key_up, synth_mouse, window_visibility};

#[cfg(all(target_os = "windows", any(debug_assertions, feature = "devtools")))]
pub(crate) fn snapshot_backend() -> &'static str {
    "desktop-rectangle"
}

#[cfg(all(target_os = "windows", any(debug_assertions, feature = "devtools")))]
pub(crate) fn snapshot_window(
    window: &gpui::Window,
    path: &Path,
    reply: fn(&Path, anyhow::Result<()>),
) {
    reply(path, windows::snapshot_window(window, path));
}

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::RenderImage;
use image::ImageDecoder as _;
use iris_core::locale::UiLocale;

/// Construct the native backend directly so GPUI does not embed a second Windows manifest.
pub(crate) fn application() -> gpui::Application {
    #[cfg(target_os = "macos")]
    let platform: Rc<dyn gpui::Platform> = Rc::new(gpui_platform_macos::MacPlatform::new(false));
    #[cfg(target_os = "windows")]
    let platform: Rc<dyn gpui::Platform> = Rc::new(
        gpui_platform_windows::WindowsPlatform::new(false)
            .expect("failed to initialize Windows platform"),
    );
    gpui::Application::with_platform(platform)
}

/// Events from the native window drop target that GPUI's file-only pipeline
/// cannot express: browser URL drags and the pointer position while dragging
/// local subtitle files. Local file drops themselves still travel through
/// GPUI's `FileDropEvent` → `.on_drop`.
pub(crate) enum NativeDropEvent {
    /// A browser image/link URL drag entered (`true`) or left (`false`) the window.
    UrlHover(bool),
    /// A validated `http(s)` media URL was dropped on the window.
    UrlDrop(String),
    /// Window-logical pointer position (top-left origin) while dragging local
    /// subtitle files; `None` once the drag leaves or carries anything else.
    /// Which slot that position targets is decided by the UI from the video
    /// area geometry, never by the platform.
    SubtitleHover(Option<gpui::Point<gpui::Pixels>>),
}

/// True when a drag payload is a non-empty set of supported subtitle files.
pub(crate) fn is_subtitle_drop<P: AsRef<Path>>(paths: &[P]) -> bool {
    !paths.is_empty()
        && paths
            .iter()
            .all(|path| iris_core::library::is_subtitle(path.as_ref()))
}

pub(crate) fn install_external_drop_target(
    window: &gpui::Window,
    cx: &gpui::App,
    on_event: impl Fn(NativeDropEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) {
    let context = window.to_async(cx);
    let forward = move |event| {
        let _ = context
            .clone()
            .update(|window, cx| on_event(event, window, cx));
    };
    #[cfg(target_os = "macos")]
    macos::install_external_drop_target(window, forward);
    #[cfg(target_os = "windows")]
    {
        // The OLE target replaces GPUI's native registration. Dispatch file
        // events before borrowing WindowShell so GPUI can hit-test child targets.
        let files = window.to_async(cx);
        windows::install_external_drop_target(window, forward, move |event| {
            let _ = files.clone().update(|window, cx| {
                window.dispatch_event(gpui::PlatformInput::FileDrop(event), cx);
            });
        });
    }
}

/// Returns the first `http(s)` media URL line in dropped text or URI-list content.
/// URI-list comments (`#`) and non-URL lines are ignored; URLs use the same
/// validation as the Open URL dialog.
pub(crate) fn dropped_url_from_text(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .find_map(|line| iris_base::net::http_client::validate_stream_url(line).ok())
        .map(|url| url.to_string())
}

// AppKit already delivers all supported pinch input through GPUI.
#[cfg(target_os = "macos")]
pub(crate) fn touchscreen_pinches(
    _window: &gpui::Window,
) -> Option<futures::channel::mpsc::Receiver<gpui::PinchEvent>> {
    None
}

/// Win32 touchscreens give absolute finger distance, GPUI consumes per-update scale changes.
/// Keep the baseline per window and gesture. A dropped sample must not lose the next delta.
#[cfg(any(target_os = "windows", test))]
struct TouchZoom {
    baseline: Option<(u32, u32)>,
    tx: futures::channel::mpsc::Sender<gpui::PinchEvent>,
}

#[cfg(any(target_os = "windows", test))]
impl TouchZoom {
    fn sample(
        &mut self,
        sequence: u32,
        distance: u32,
        phase: gpui::TouchPhase,
        position: gpui::Point<gpui::Pixels>,
    ) {
        let previous = self.baseline.take();
        if distance == 0 || phase == gpui::TouchPhase::Cancelled {
            return;
        }
        if phase != gpui::TouchPhase::Ended {
            self.baseline = Some((sequence, distance));
        }
        if phase == gpui::TouchPhase::Started {
            return;
        }
        if let Some((id, last)) = previous
            && id == sequence
            && last != distance
        {
            let event = gpui::PinchEvent {
                delta: distance as f32 / last as f32 - 1.0,
                position,
                phase,
                ..Default::default()
            };
            if self.tx.try_send(event).is_err() && phase != gpui::TouchPhase::Ended {
                self.baseline = previous;
            }
        }
    }
}

/// Native traffic-light slot right after the zoom button, in window points (top-left origin).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NativeLightSlot {
    pub(crate) center_x: f32,
    pub(crate) center_y: f32,
    pub(crate) diameter: f32,
    pub(crate) spacing: f32,
    /// AppKit draws plain discs, not shaded ones, for apps linked against an SDK
    /// older than macOS 26. Release builds currently are.
    pub(crate) flat: bool,
}

/// Shared bounds sanity gate for native `prepare_set_window_bounds` (macOS + Windows).
/// Allows compact custom workbench initial sizes down to `WORKBENCH_MIN_WIDTH × WORKBENCH_MIN_HEIGHT`
/// while standard `480×300` floors stay enforced in `ui/chrome/geometry.rs`.
pub(super) fn valid_window_bounds_request(
    is_fullscreen: bool,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> bool {
    !is_fullscreen
        && x.is_finite()
        && y.is_finite()
        && w.is_finite()
        && h.is_finite()
        && w >= iris_api::workbench_view::WORKBENCH_MIN_WIDTH as f32
        && h >= iris_api::workbench_view::WORKBENCH_MIN_HEIGHT as f32
}

pub(crate) const IS_MACOS: bool = cfg!(target_os = "macos");
pub(crate) const IS_WINDOWS: bool = cfg!(target_os = "windows");

pub(crate) const fn reveal_in_file_manager_label(locale: UiLocale) -> &'static str {
    if IS_MACOS {
        locale.pick("在访达中显示", "Reveal in Finder")
    } else {
        locale.pick("在资源管理器中显示", "Show in Explorer")
    }
}

#[cfg(any(test, debug_assertions, feature = "devtools"))]
pub(crate) fn is_disposable_devtools_profile(
    env: impl Fn(&'static str) -> Option<std::ffi::OsString>,
) -> bool {
    // Empty overrides select the real profile or OS vault.
    ["IRIS_CONTROL", "IRIS_TEST_VAULT", "IRIS_SETTINGS"]
        .into_iter()
        .all(|name| env(name).is_some_and(|value| !value.is_empty()))
}

fn interactive_startup(
    test: bool,
    env: impl Fn(&'static str) -> Option<std::ffi::OsString>,
) -> bool {
    if test
        || ["CI", "IRIS_HEADLESS", "SSH_CONNECTION"]
            .into_iter()
            .any(|name| env(name).is_some())
    {
        return false;
    }
    #[cfg(any(test, debug_assertions, feature = "devtools"))]
    if is_disposable_devtools_profile(env) {
        return false;
    }
    true
}

/// A double-click launch has no visible stderr and GPUI is not yet initialized.
/// Only pass the fixed localized message, never a path or an OS error.
pub(crate) fn show_profile_error(message: &'static str) {
    if !interactive_startup(cfg!(test), std::env::var_os) {
        return;
    }
    #[cfg(target_os = "macos")]
    macos::show_profile_error(message);
    #[cfg(target_os = "windows")]
    windows::show_profile_error(message);
}

/// User choice returned by the native startup crash-loop recovery prompt
/// ([`prompt_safe_mode_choice`]), displayed before creating `PluginHost`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SafeModePromptChoice {
    SafeMode,
    NormalRetry,
    Quit,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
struct SafeModePromptCopy {
    title: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    macos_body: String,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    windows_body: String,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    safe_mode_btn: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    normal_retry_btn: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    quit_btn: &'static str,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn safe_mode_prompt_copy(consecutive_failures: u32, locale: UiLocale) -> SafeModePromptCopy {
    let count = consecutive_failures.max(1);
    match locale {
        UiLocale::ZhHans => SafeModePromptCopy {
            title: "Iris 上次未能正常启动",
            macos_body: format!(
                "Iris 已连续 {count} 次未能完成正常启动，可能是已安装的插件或自定义工作台导致的。\n\n安全模式不会加载或运行任何插件，并保留你的媒体库与配置数据，便于你禁用或卸载问题插件。\n\n你也可以在启动时按住 Shift 键，或使用 --safe-mode 参数进入安全模式。"
            ),
            windows_body: format!(
                "Iris 已连续 {count} 次未能完成正常启动，可能是已安装的插件或自定义工作台导致的。\n\n安全模式不会加载或运行任何插件，并保留你的媒体库与配置数据，便于你禁用或卸载问题插件。\n\n• 选择“是(Y)”：以安全模式打开（默认）\n• 选择“否(N)”：正常启动\n• 选择“取消”：退出\n\n提示：启动时按住 Shift 键或使用 --safe-mode 参数也可直接进入安全模式。"
            ),
            safe_mode_btn: "以安全模式打开",
            normal_retry_btn: "正常启动",
            quit_btn: "退出",
        },
        UiLocale::En => SafeModePromptCopy {
            title: "Iris Did Not Start Normally",
            macos_body: format!(
                "Iris failed to finish starting normally {count} times in a row. An installed plugin or custom workbench may be causing the issue.\n\nSafe Mode skips loading all plugins while keeping your library and settings intact so you can disable or uninstall problematic plugins.\n\nYou can also enter Safe Mode anytime by holding Shift at launch or passing --safe-mode."
            ),
            windows_body: format!(
                "Iris failed to finish starting normally {count} times in a row. An installed plugin or custom workbench may be causing the issue.\n\nSafe Mode skips loading all plugins while keeping your library and settings intact so you can disable or uninstall problematic plugins.\n\n• Yes: Open in Safe Mode (default)\n• No: Start Normally\n• Cancel: Quit\n\nTip: You can also hold Shift at launch or pass --safe-mode to enter Safe Mode directly."
            ),
            safe_mode_btn: "Open in Safe Mode",
            normal_retry_btn: "Start Normally",
            quit_btn: "Quit",
        },
    }
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
struct SafeModeConflictCopy {
    title: &'static str,
    body: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ok_btn: &'static str,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
const fn safe_mode_conflict_copy(locale: UiLocale) -> SafeModeConflictCopy {
    match locale {
        UiLocale::ZhHans => SafeModeConflictCopy {
            title: "无法以安全模式启动 Iris",
            body: if IS_MACOS {
                "检测到另一个 Iris 实例正在运行，本次未进入安全模式，也不会向正在运行的实例转发请求。\n\n请先退出正在运行的 Iris（若已无响应，请使用“强制退出”或“活动监视器”结束该进程），然后再以安全模式重新启动 Iris。"
            } else {
                "检测到另一个 Iris 实例正在运行，本次未进入安全模式，也不会向正在运行的实例转发请求。\n\n请先退出正在运行的 Iris（若已无响应，请使用“任务管理器”结束该进程），然后再以安全模式重新启动 Iris。"
            },
            ok_btn: "好",
        },
        UiLocale::En => SafeModeConflictCopy {
            title: "Cannot Start Iris in Safe Mode",
            body: if IS_MACOS {
                "Another Iris instance is already running, so Safe Mode was not entered and no request was forwarded.\n\nQuit the running Iris instance first (or Force Quit it if unresponsive), then relaunch Iris in Safe Mode."
            } else {
                "Another Iris instance is already running, so Safe Mode was not entered and no request was forwarded.\n\nQuit the running Iris instance first (or end it in Task Manager if unresponsive), then relaunch Iris in Safe Mode."
            },
            ok_btn: "OK",
        },
    }
}

/// Maps macOS `NSAlert runModal` return codes (`NSAlertFirstButtonReturn = 1000`, etc.)
/// to [`SafeModePromptChoice`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const fn macos_alert_response_to_choice(response: isize) -> SafeModePromptChoice {
    const NS_ALERT_FIRST_BUTTON_RETURN: isize = 1000;
    const NS_ALERT_SECOND_BUTTON_RETURN: isize = 1001;
    match response {
        NS_ALERT_FIRST_BUTTON_RETURN => SafeModePromptChoice::SafeMode,
        NS_ALERT_SECOND_BUTTON_RETURN => SafeModePromptChoice::NormalRetry,
        _ => SafeModePromptChoice::Quit,
    }
}

/// Maps Win32 `MessageBoxW` return codes (`IDYES = 6`, `IDNO = 7`, `IDCANCEL = 2`)
/// to [`SafeModePromptChoice`].
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) const fn win32_messagebox_result_to_choice(result: i32) -> SafeModePromptChoice {
    const IDYES_RAW: i32 = 6;
    const IDNO_RAW: i32 = 7;
    match result {
        IDYES_RAW => SafeModePromptChoice::SafeMode,
        IDNO_RAW => SafeModePromptChoice::NormalRetry,
        _ => SafeModePromptChoice::Quit,
    }
}

/// Returns `true` when the Shift modifier key is currently held during an interactive launch.
///
/// Safe to call before `Application::run` / GPUI event loop initialization.
pub(crate) fn is_safe_mode_shift_held() -> bool {
    if !interactive_startup(cfg!(test), std::env::var_os) {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        macos::is_safe_mode_shift_held()
    }
    #[cfg(target_os = "windows")]
    {
        windows::is_safe_mode_shift_held()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

/// Displays a native modal dialog before creating `PluginHost` when consecutive incomplete
/// normal launches reach the crash-loop threshold.
///
/// Non-interactive environments (CI, headless, SSH, tests) default safely to
/// [`SafeModePromptChoice::SafeMode`] without blocking.
pub(crate) fn prompt_safe_mode_choice(
    consecutive_failures: u32,
    locale: UiLocale,
) -> SafeModePromptChoice {
    if !interactive_startup(cfg!(test), std::env::var_os) {
        return SafeModePromptChoice::SafeMode;
    }
    #[cfg(target_os = "macos")]
    {
        let copy = safe_mode_prompt_copy(consecutive_failures, locale);
        macos::prompt_safe_mode_choice(
            copy.title,
            &copy.macos_body,
            copy.safe_mode_btn,
            copy.normal_retry_btn,
            copy.quit_btn,
        )
    }
    #[cfg(target_os = "windows")]
    {
        let copy = safe_mode_prompt_copy(consecutive_failures, locale);
        windows::prompt_safe_mode_choice(copy.title, &copy.windows_body)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (consecutive_failures, locale);
        SafeModePromptChoice::SafeMode
    }
}

/// Displays a native modal alert explaining that another Iris instance is already running,
/// so Safe Mode was not entered and nothing was forwarded. Never terminates the running instance.
pub(crate) fn show_safe_mode_instance_conflict(locale: UiLocale) {
    if !interactive_startup(cfg!(test), std::env::var_os) {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let copy = safe_mode_conflict_copy(locale);
        macos::show_safe_mode_instance_conflict(copy.title, copy.body, copy.ok_btn);
    }
    #[cfg(target_os = "windows")]
    {
        let copy = safe_mode_conflict_copy(locale);
        windows::show_safe_mode_instance_conflict(copy.title, copy.body);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = locale;
    }
}

/// Filters process launch arguments for a clean normal-mode relaunch: strips `--safe-mode`
/// option flags before `--` while preserving positional paths and literal args after `--`.
pub(super) fn filter_relaunch_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Vec<std::ffi::OsString> {
    let mut out = Vec::new();
    let mut literal = false;
    for arg in args {
        if !literal && arg == "--" {
            literal = true;
            out.push(arg);
            continue;
        }
        if !literal && arg == "--safe-mode" {
            continue;
        }
        out.push(arg);
    }
    if out.last().is_some_and(|a| a == "--") {
        out.pop();
    }
    out
}

/// Spawns a fresh detached normal-mode Iris process (`std::env::current_exe()`)
/// with `--safe-mode` stripped from the inherited arguments.
///
/// Callers exiting a Safe Mode process should release their single-instance lock
/// (`crate::instance::release_primary_instance_lock()`) right before calling this helper.
pub(crate) fn relaunch_normal() -> anyhow::Result<()> {
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe()?;
    let args = filter_relaunch_args(std::env::args_os().skip(1));
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }

    let _child = cmd.spawn()?;
    Ok(())
}

/// Clears only Iris's own OS-level recent documents / taskbar Jump List entries.
///
/// - Windows: clears Iris's Automatic & Custom Jump List destinations scoped to the current
///   process / AppUserModelID without touching other applications' global Recent Documents.
/// - macOS: clears `[[NSDocumentController sharedDocumentController] clearRecentDocuments:nil]`.
pub(crate) fn clear_os_recent_documents() {
    // A disposable devtools profile must not clear the user's OS recent list.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if is_disposable_devtools_profile(std::env::var_os) {
        return;
    }
    #[cfg(target_os = "macos")]
    macos::clear_os_recent_documents();
    #[cfg(target_os = "windows")]
    windows::clear_os_recent_documents();
}

/// Whether the system can show the original file as the desktop picture without conversion.
pub(crate) fn supports_desktop_background(path: &Path) -> bool {
    if IS_WINDOWS {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["bmp", "gif", "jpeg", "jpg", "png", "tif", "tiff"]
                    .iter()
                    .any(|known| ext.eq_ignore_ascii_case(known))
            })
    } else {
        !iris_core::photo::is_preview_format(path)
    }
}

/// Pure COM initialization classification for Windows `CoInitializeEx` HRESULTs so
/// `RPC_E_CHANGED_MODE` proceeds cleanly without disturbing GPUI's apartment refcount.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComInitAction {
    /// `S_OK` (`0x00000000`) or `S_FALSE` (`0x00000001`): caller owns a COM init refcount.
    ProceedAndUninit,
    /// `RPC_E_CHANGED_MODE` (`0x80010106`): COM already initialized on this thread in another mode.
    ProceedWithoutUninit,
    /// Unrecoverable COM initialization failure.
    Abort,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) const fn classify_com_init_hr(hr: i32) -> ComInitAction {
    const S_OK_RAW: i32 = 0x0000_0000;
    const S_FALSE_RAW: i32 = 0x0000_0001;
    const RPC_E_CHANGED_MODE_RAW: i32 = 0x8001_0106_u32 as i32;
    match hr {
        S_OK_RAW | S_FALSE_RAW => ComInitAction::ProceedAndUninit,
        RPC_E_CHANGED_MODE_RAW => ComInitAction::ProceedWithoutUninit,
        _ => ComInitAction::Abort,
    }
}

/// Detects the active system locale tag (e.g. `zh-Hans-CN`, `en-US`) using native OS APIs
/// (`NSLocale::preferredLanguages` on macOS, `GetUserDefaultLocaleName` on Windows) with
/// `IRIS_LOCALE` override and standard POSIX environment fallback.
pub(crate) fn system_locale_tag() -> Option<String> {
    if let Ok(explicit) = std::env::var("IRIS_LOCALE") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(tag) = macos::system_locale_tag() {
        return Some(tag);
    }
    #[cfg(target_os = "windows")]
    if let Some(tag) = windows::system_locale_tag() {
        return Some(tag);
    }
    iris_core::locale::detect_env_locale_tag()
}

/// Pure ref-count transition helper for process-wide sleep prevention (Windows
/// `SetThreadExecutionState`), ensuring `ES_DISPLAY_REQUIRED` stays asserted while
/// any window is actively playing video and only clears when the count reaches zero.
///
/// Returns `Some(true)` on the `0 -> 1` edge (acquire), `Some(false)` on the `1 -> 0`
/// edge (release), or `None` when the OS power state does not need to change.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn step_sleep_preventer_refcount(
    active_count: &AtomicUsize,
    slot_active: &mut bool,
    want_active: bool,
) -> Option<bool> {
    if want_active == *slot_active {
        return None;
    }
    *slot_active = want_active;
    if want_active {
        let prev = active_count.fetch_add(1, Ordering::AcqRel);
        (prev == 0).then_some(true)
    } else {
        let prev = active_count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .unwrap_or(0);
        (prev == 1).then_some(false)
    }
}

/// Active monitor geometry in the same logical coordinates as `gpui::Window::bounds()`,
/// plus system-bar insets (`menu bar` / `Dock` on macOS, `rcWork` taskbar insets on Windows).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayWorkBounds {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) top_inset: f32,
    pub(crate) left_inset: f32,
    pub(crate) right_inset: f32,
    pub(crate) bottom_inset: f32,
}

impl DisplayWorkBounds {
    /// Replaces transient invalid display metrics with a safe window-sized fallback before any
    /// geometry arithmetic or `clamp` calls. GPUI can briefly report non-finite bounds while a
    /// window crosses displays or the compositor is rebuilding a surface.
    pub(crate) fn sanitized(self) -> Self {
        let finite_positive = |value: f32, fallback: f32| {
            if value.is_finite() && value > 0.0 {
                value
            } else {
                fallback
            }
        };
        let nonnegative = |value: f32| {
            if value.is_finite() && value >= 0.0 {
                value
            } else {
                0.0
            }
        };
        Self {
            x: if self.x.is_finite() { self.x } else { 0.0 },
            y: if self.y.is_finite() { self.y } else { 0.0 },
            w: finite_positive(self.w, iris_app::MIN_WINDOW_SIZE.0),
            h: finite_positive(self.h, iris_app::MIN_WINDOW_SIZE.1),
            top_inset: nonnegative(self.top_inset),
            left_inset: nonnegative(self.left_inset),
            right_inset: nonnegative(self.right_inset),
            bottom_inset: nonnegative(self.bottom_inset),
        }
    }

    /// Returns the usable screen work rectangle excluding system bars (menu bar / Dock / taskbar).
    pub(crate) fn usable_work_rect(self) -> iris_app::WorkRect {
        let mut work = self.visible_work_rect();
        work.w = work.w.max(iris_app::MIN_WINDOW_SIZE.0);
        work.h = work.h.max(iris_app::MIN_WINDOW_SIZE.1);
        work
    }

    /// Actual available space, before imposing the normal player's size floor.
    pub(crate) fn visible_work_rect(self) -> iris_app::WorkRect {
        let display = self.sanitized();
        let left = display.left_inset;
        let top = display.top_inset;
        let right = display.right_inset;
        let bottom = display.bottom_inset;
        let x = display.x + left;
        let y = display.y + top;
        let usable_w = display.w - left - right;
        let usable_h = display.h - top - bottom;
        iris_app::WorkRect {
            // Display APIs can briefly report extreme finite coordinates while a window
            // crosses displays. Never let the inset arithmetic turn those into infinity.
            x: if x.is_finite() { x } else { display.x },
            y: if y.is_finite() { y } else { display.y },
            w: usable_w.max(0.),
            h: usable_h.max(0.),
        }
    }
}

/// Interactive window resize aspect-ratio constraint for fit-to-video windowed playback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowAspectLock {
    /// Logical client width floor for this presentation, independent of the media ratio.
    pub(crate) min_width: f32,
    /// Effective displayed video aspect ratio (`width / height`, strictly positive & finite).
    pub(crate) aspect: f32,
    /// Non-video horizontal chrome width in logical points (e.g. docked sidebar).
    pub(crate) chrome_w: f32,
    /// Non-video vertical chrome height in logical points (e.g. docked titlebar + dock).
    pub(crate) chrome_h: f32,
}

/// Converts GPUI macOS screen-local top-left `rect = (x, y, w, h)` into an AppKit global
/// bottom-left `NSRect` tuple `(origin.x, origin.y, width, height)` for a screen whose
/// `NSScreen.frame` has `(screen_x, screen_y, screen_h)`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn macos_cocoa_frame(
    screen_frame: (f64, f64, f64),
    rect: (f32, f32, f32, f32),
) -> (f64, f64, f64, f64) {
    let (screen_x, screen_y, screen_h) = screen_frame;
    let (x, y, w, h) = rect;
    let cx = screen_x + f64::from(x);
    let cy = screen_y + screen_h - f64::from(y) - f64::from(h);
    let width = f64::from(w);
    let height = f64::from(h);
    (
        if cx.is_finite() { cx } else { screen_x },
        if cy.is_finite() { cy } else { screen_y },
        if width.is_finite() { width } else { 0.0 },
        if height.is_finite() { height } else { 0.0 },
    )
}

/// Converts a desired logical client-area rect `(x, y, w, h)` at DPI `scale` into the physical
/// outer window `(x, y, w, h)` for `SetWindowPos`, preserving exact asymmetric DWM frame borders.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn win32_outer_rect_for_client(
    rect: (f32, f32, f32, f32),
    scale: f32,
    win_rc: (i32, i32, i32, i32),
    cli_rc: (i32, i32, i32, i32),
    cli_origin: (i32, i32),
) -> (i32, i32, i32, i32) {
    let (x, y, w, h) = rect;
    let s = if scale.is_finite() && scale > 0. {
        scale
    } else {
        1.0
    };
    let left_off = cli_origin.0.saturating_sub(win_rc.0);
    let top_off = cli_origin.1.saturating_sub(win_rc.1);
    let w_off = win_rc
        .2
        .saturating_sub(win_rc.0)
        .saturating_sub(cli_rc.2.saturating_sub(cli_rc.0));
    let h_off = win_rc
        .3
        .saturating_sub(win_rc.1)
        .saturating_sub(cli_rc.3.saturating_sub(cli_rc.1));
    let target_cli_x = (x * s).round() as i32;
    let target_cli_y = (y * s).round() as i32;
    let target_cli_w = (w * s).round() as i32;
    let target_cli_h = (h * s).round() as i32;
    (
        target_cli_x.saturating_sub(left_off),
        target_cli_y.saturating_sub(top_off),
        target_cli_w.saturating_add(w_off).max(1),
        target_cli_h.saturating_add(h_off).max(1),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MediaKey {
    Play,
    Pause,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Toggle,
    Next,
    Prev,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Seek(f64),
}

pub(crate) struct NowPlaying<'a> {
    pub(crate) title: String,
    pub(crate) is_video: bool,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) loaded: bool,
    pub(crate) state: &'a iris_core::player::PlaybackState,
}

impl<'a> NowPlaying<'a> {
    pub(crate) fn new(
        info: iris_app::NowPlayingSnapshot,
        view: iris_app::PlaybackView<'a>,
    ) -> Self {
        Self {
            title: info.title,
            is_video: info.is_video,
            loaded: view.is_loaded(),
            state: view.state(),
        }
    }
}

/// Default folder for saved screenshots (`Desktop` on macOS, `Pictures`/`Desktop` on Windows).
pub(crate) fn default_screenshot_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(h) = std::env::var_os("HOME") {
            let desktop = PathBuf::from(&h).join("Desktop");
            if desktop.is_dir() {
                return desktop;
            }
            return PathBuf::from(h);
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(path) = windows::known_screenshot_dir() {
            return path;
        }
        if let Some(home) = std::env::var_os("USERPROFILE") {
            let pics = PathBuf::from(&home).join("Pictures");
            if pics.is_dir() {
                return pics;
            }
            let desktop = PathBuf::from(&home).join("Desktop");
            if desktop.is_dir() {
                return desktop;
            }
            return PathBuf::from(home);
        }
    }
    std::env::temp_dir()
}

/// Decodes a compact straight-BGRA `RenderImage` thumbnail from a local path or read-only
/// archive photo URI entirely in memory (ZERO temp files).
pub(crate) fn decode_thumbnail_uri(
    uri: &iris_core::media_uri::MediaUri,
    max_dim: u32,
    expected: Option<&iris_core::photo::FileVersion>,
) -> Option<Arc<RenderImage>> {
    match uri {
        iris_core::media_uri::MediaUri::Local(path) => decode_thumbnail(path, max_dim),
        iris_core::media_uri::MediaUri::Archive { archive, entry } => {
            let bytes = iris_core::archive::read_entry_bytes(
                archive,
                entry,
                iris_core::archive::MAX_PHOTO_ENTRY_BYTES,
                expected,
            )
            .ok()?;
            decode_thumbnail_bytes(&bytes, max_dim)
        }
        _ => None,
    }
}

/// Decodes a compact straight-BGRA `RenderImage` thumbnail from bounded in-memory bytes.
pub(crate) fn decode_thumbnail_bytes(bytes: &[u8], max_dim: u32) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() {
        return None;
    }
    let max_dim = max_dim.clamp(1, 2048);
    #[cfg(target_os = "macos")]
    if let Some(img) = macos::decode_thumbnail_imageio_bytes(bytes, max_dim) {
        return Some(img);
    }
    #[cfg(target_os = "windows")]
    if let Some(img) = windows::decode_thumbnail_wic_bytes(bytes, max_dim) {
        return Some(img);
    }
    decode_thumbnail_fallback(
        image::ImageReader::new(std::io::Cursor::new(bytes)),
        max_dim,
        || iris_core::photo::exif_orientation_bytes(bytes, None),
    )
}

/// Decodes a compact straight-BGRA `RenderImage` thumbnail entirely in memory.
pub(crate) fn decode_thumbnail(path: &Path, max_dim: u32) -> Option<Arc<RenderImage>> {
    let max_dim = max_dim.clamp(1, 2048);
    if iris_core::photo::is_preview_format(path) {
        return preview::thumbnail(path, max_dim);
    }
    #[cfg(target_os = "macos")]
    if let Some(img) = macos::decode_thumbnail_imageio(path, max_dim) {
        return Some(img);
    }
    #[cfg(target_os = "windows")]
    if let Some(img) = windows::decode_thumbnail_wic(path, max_dim) {
        return Some(img);
    }
    decode_thumbnail_fallback(image::ImageReader::open(path).ok()?, max_dim, || {
        iris_core::photo::exif_orientation(path)
    })
}

const MAX_SOURCE_DIM: u32 = 16_384;

fn valid_thumbnail_source(width: u64, height: u64) -> bool {
    let limit = u64::from(MAX_SOURCE_DIM);
    (1..=limit).contains(&width) && (1..=limit).contains(&height) && width * height <= 100_000_000
}

/// Bound the decoder's working memory after accounting for its output buffer.
fn bounded_image_decoder<'a>(
    mut reader: image::ImageReader<impl std::io::BufRead + std::io::Seek + 'a>,
    max_dim: u32,
    max_bytes: u64,
) -> Option<impl image::ImageDecoder + 'a> {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(max_bytes);
    limits.max_image_width = Some(max_dim);
    limits.max_image_height = Some(max_dim);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if !valid_thumbnail_source(width.into(), height.into()) {
        return None;
    }
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    Some(decoder)
}

fn decode_thumbnail_fallback(
    reader: image::ImageReader<impl std::io::BufRead + std::io::Seek>,
    max_dim: u32,
    orientation: impl FnOnce() -> u16,
) -> Option<Arc<RenderImage>> {
    let decoder = bounded_image_decoder(
        reader.with_guessed_format().ok()?,
        MAX_SOURCE_DIM,
        128 << 20,
    )?;
    let img = image::DynamicImage::from_decoder(decoder).ok()?;
    let thumb = apply_exif_orientation(img.thumbnail(max_dim, max_dim), orientation());
    Some(render_image_from_rgba(thumb.into_rgba8()))
}

/// Hour, minute and second in the system time zone.
#[cfg(target_os = "macos")]
pub(crate) fn local_time() -> (u32, u32, u32) {
    // SAFETY: `time` accepts a null pointer. `localtime_r` writes only to the
    // zero-initialised `tm` on this stack; the zone pointer is never read.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        (tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32)
    }
}

/// Hour, minute and second in the system time zone.
#[cfg(target_os = "windows")]
pub(crate) fn local_time() -> (u32, u32, u32) {
    // SAFETY: no arguments; returns the time by value.
    let now = unsafe { ::windows::Win32::System::SystemInformation::GetLocalTime() };
    (now.wHour.into(), now.wMinute.into(), now.wSecond.into())
}

/// Wraps a tightly-packed straight-BGRA pixel buffer (such as [`iris_core::player::PreviewFrame`])
/// into a GPUI [`RenderImage`] without swapping channels.
pub(crate) fn render_image_from_bgra(
    width: u32,
    height: u32,
    bgra: Vec<u8>,
) -> Option<Arc<RenderImage>> {
    let bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if bytes == 0 || bytes != bgra.len() {
        return None;
    }
    let buf = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buf)])))
}

fn render_image_from_rgba(mut rgba: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2); // GPUI expects straight BGRA.
    }
    Arc::new(RenderImage::new([image::Frame::new(rgba)]))
}

/// Decoded embedded cover art for a local audio file, ready for GPUI rendering
/// and aspect-ratio-preserving music-mode window fitting.
#[derive(Clone)]
pub(crate) struct DecodedAudioCover {
    pub(crate) image: Arc<RenderImage>,
    /// Oriented cover dimensions `(width, height)` in pixels (both `>= 1`).
    pub(crate) display_size: (u32, u32),
}

const MAX_AUDIO_COVER_SOURCE_DIM: u32 = 8192;
const MAX_AUDIO_COVER_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_AUDIO_COVER_RENDER_DIM: u32 = 1440;

/// Extracts and decodes embedded cover art from a local audio file off the UI thread.
pub(crate) fn decode_audio_cover(path: &Path) -> Option<DecodedAudioCover> {
    let cover = iris_core::audio_cover::extract_embedded_cover(path)?;
    decode_audio_cover_bytes(&cover.bytes)
}

/// Decodes raw embedded cover-art image bytes (JPEG / PNG / WebP / GIF / TIFF)
/// under strict dimension and memory caps into a straight-BGRA [`RenderImage`].
pub(crate) fn decode_audio_cover_bytes(bytes: &[u8]) -> Option<DecodedAudioCover> {
    if bytes.is_empty() || bytes.len() > iris_core::audio_cover::MAX_AUDIO_COVER_BYTES {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    if !matches!(
        format,
        image::ImageFormat::Jpeg
            | image::ImageFormat::Png
            | image::ImageFormat::WebP
            | image::ImageFormat::Gif
            | image::ImageFormat::Tiff
    ) {
        return None;
    }
    let (decoded, orientation) = decode_image_bytes(
        bytes,
        format,
        MAX_AUDIO_COVER_SOURCE_DIM,
        MAX_AUDIO_COVER_DECODE_BYTES,
        |alloc| alloc <= MAX_AUDIO_COVER_DECODE_BYTES,
    )?;
    let mut scaled = if decoded.width() > MAX_AUDIO_COVER_RENDER_DIM
        || decoded.height() > MAX_AUDIO_COVER_RENDER_DIM
    {
        decoded.resize(
            MAX_AUDIO_COVER_RENDER_DIM,
            MAX_AUDIO_COVER_RENDER_DIM,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        decoded
    };
    scaled.apply_orientation(orientation);
    let display_size = (scaled.width().max(1), scaled.height().max(1));
    Some(DecodedAudioCover {
        image: render_image_from_rgba(scaled.into_rgba8()),
        display_size,
    })
}

/// The thumbnail cache holds 96 images, so a full one stays below 40 MiB.
const MAX_REMOTE_THUMB_DIM: u32 = 320;

/// Network thumbnails never become native file paths or GPU-loaded URLs.
pub(crate) fn decode_remote_thumbnail(
    bytes: &[u8],
    reserve: &mut dyn FnMut(u64) -> bool,
) -> Option<Arc<RenderImage>> {
    if bytes.len() > 4 << 20 {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    if !matches!(
        format,
        image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP
    ) {
        return None;
    }
    let (decoded, orientation) = decode_image_bytes(bytes, format, 4096, 64 << 20, reserve)?;
    // Fit the box BEFORE rotating/flipping so EXIF-oriented high-res images never rotate
    // up to 16M pixels. The audio card draws covers at about 210 points.
    let mut thumb = if decoded.width().max(decoded.height()) > MAX_REMOTE_THUMB_DIM {
        decoded.thumbnail(MAX_REMOTE_THUMB_DIM, MAX_REMOTE_THUMB_DIM)
    } else {
        decoded
    };
    thumb.apply_orientation(orientation);
    Some(render_image_from_rgba(thumb.into_rgba8()))
}

#[derive(Default)]
pub(crate) struct WebpMetadata {
    pub(crate) exif: std::ops::Range<usize>,
    pub(crate) has_icc: bool,
}

/// image 0.25 does not pass allocation limits to image-webp's metadata
/// readers. Inspect only top-level RIFF headers, without copying payloads or
/// trusting VP8X flags. Use the same caps as iris-core's WebP header probe.
pub(crate) fn webp_metadata(
    mut input: impl std::io::Read + std::io::Seek,
    length: u64,
) -> Option<WebpMetadata> {
    let mut header = [0; 12];
    input.read_exact(&mut header).ok()?;
    let end = 8 + u64::from(u32::from_le_bytes(header[4..8].try_into().ok()?));
    if &header[..4] != b"RIFF" || &header[8..] != b"WEBP" || end != length {
        return None;
    }
    let mut meta = WebpMetadata::default();
    let mut pos = 12;
    for _ in 0..4096 {
        if pos + 8 > end {
            break;
        }
        let mut chunk = [0; 8];
        input.read_exact(&mut chunk).ok()?;
        let n = u64::from(u32::from_le_bytes(chunk[4..].try_into().ok()?));
        let start = pos + 8;
        pos = start + n + (n & 1);
        if pos > end {
            return None;
        }
        match &chunk[..4] {
            b"EXIF" if n > 1 << 20 => return None,
            b"EXIF" if meta.exif.is_empty() => {
                meta.exif = usize::try_from(start).ok()?..usize::try_from(start + n).ok()?;
            }
            b"ICCP" if n > 4 << 20 => return None,
            b"ICCP" => meta.has_icc = true,
            _ => {}
        }
        input.seek_relative((pos - start) as i64).ok()?;
    }
    (pos == end).then_some(meta)
}

fn decode_image_bytes(
    bytes: &[u8],
    format: image::ImageFormat,
    max_dim: u32,
    max_bytes: u64,
    reserve: impl FnOnce(u64) -> bool,
) -> Option<(image::DynamicImage, image::metadata::Orientation)> {
    use image::metadata::Orientation;
    use std::io::Cursor;
    let webp = if format == image::ImageFormat::WebP {
        Some(webp_metadata(Cursor::new(bytes), bytes.len() as u64)?)
    } else {
        None
    };
    let reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut decoder = bounded_image_decoder(reader, max_dim, max_bytes)?;
    let (w, h) = decoder.dimensions();
    let rgba_bytes = u64::from(w) * u64::from(h) * 4;
    if rgba_bytes > max_bytes || !reserve(decoder.total_bytes().max(rgba_bytes)) {
        return None;
    }
    let orientation = if let Some(meta) = webp {
        let data = bytes.get(meta.exif)?;
        let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
        Orientation::from_exif_chunk(tiff).unwrap_or(Orientation::NoTransforms)
    } else {
        decoder.orientation().ok()?
    };
    Some((
        image::DynamicImage::from_decoder(decoder).ok()?,
        orientation,
    ))
}

pub(crate) fn apply_exif_orientation(
    mut img: image::DynamicImage,
    orientation: u16,
) -> image::DynamicImage {
    if let Ok(value) = u8::try_from(orientation)
        && let Some(transform) = image::metadata::Orientation::from_exif(value)
    {
        img.apply_orientation(transform);
    }
    img
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{
        ComInitAction, classify_com_init_hr, decode_audio_cover_bytes, decode_remote_thumbnail,
        dropped_url_from_text, macos_cocoa_frame, render_image_from_bgra,
        step_sleep_preventer_refcount, win32_outer_rect_for_client,
    };

    #[test]
    fn desktop_background_is_offered_only_for_formats_the_system_shows() {
        let offered = |name: &str| super::supports_desktop_background(name.as_ref());
        for name in ["a.jpg", "b.JPEG", "c.png", "d.tiff"] {
            assert!(offered(name), "{name}");
        }
        for name in ["a.jxl", "b.dng", "c.NEF"] {
            assert!(!offered(name), "{name}");
        }
        // Windows cannot be relied on to decode these without optional codecs.
        for name in ["a.webp", "b.avif", "c.heic"] {
            assert_eq!(offered(name), super::IS_MACOS, "{name}");
        }
    }

    #[test]
    fn dropped_url_prefers_the_first_http_line_and_skips_comments() {
        let uri_list = "# dragged image\r\nhttps://private-user-images.githubusercontent.com/1/a.jpg?jwt=token\r\nhttps://example.invalid/other.png\r\n";
        assert_eq!(
            dropped_url_from_text(uri_list).as_deref(),
            Some("https://private-user-images.githubusercontent.com/1/a.jpg?jwt=token")
        );
        assert_eq!(
            dropped_url_from_text("  https://cdn.example.invalid/pic.webp  ").as_deref(),
            Some("https://cdn.example.invalid/pic.webp")
        );
    }

    #[test]
    fn dropped_url_rejects_non_media_schemes_and_plain_text() {
        assert_eq!(dropped_url_from_text("hello world"), None);
        assert_eq!(dropped_url_from_text("file:///tmp/a.jpg"), None);
        assert_eq!(dropped_url_from_text("javascript:alert(1)"), None);
        assert_eq!(dropped_url_from_text("ftp://example.invalid/a.jpg"), None);
    }

    #[test]
    fn profile_error_dialog_is_only_for_interactive_launches() {
        assert!(!super::interactive_startup(true, |_| None));
        let interactive = |vars: &[&str]| {
            super::interactive_startup(false, |key| vars.contains(&key).then(|| "set".into()))
        };
        assert!(interactive(&[]));
        assert!(interactive(&["IRIS_SETTINGS"]));
        assert!(!interactive(&["CI"]));
        assert!(!interactive(&["IRIS_HEADLESS"]));
        assert!(!interactive(&["SSH_CONNECTION"]));
        assert!(!interactive(&[
            "IRIS_CONTROL",
            "IRIS_TEST_VAULT",
            "IRIS_SETTINGS"
        ]));
    }

    #[test]
    fn empty_overrides_do_not_enable_disposable_profile_commands() {
        for empty in ["IRIS_CONTROL", "IRIS_TEST_VAULT", "IRIS_SETTINGS"] {
            assert!(!super::is_disposable_devtools_profile(|key| {
                Some(if key == empty { "" } else { "set" }.into())
            }));
        }
        assert!(!super::interactive_startup(false, |key| {
            (key == "CI").then(std::ffi::OsString::new)
        }));
    }

    #[test]
    fn com_init_hresult_classification_preserves_existing_apartment_refcount() {
        assert_eq!(
            classify_com_init_hr(0x0000_0000),
            ComInitAction::ProceedAndUninit
        );
        assert_eq!(
            classify_com_init_hr(0x0000_0001),
            ComInitAction::ProceedAndUninit
        );
        assert_eq!(
            classify_com_init_hr(0x8001_0106_u32 as i32),
            ComInitAction::ProceedWithoutUninit
        );
        assert_eq!(
            classify_com_init_hr(0x8000_4005_u32 as i32),
            ComInitAction::Abort
        );
    }

    #[test]
    fn sleep_preventer_refcount_only_toggles_os_on_zero_boundary() {
        let count = AtomicUsize::new(0);
        let mut win1 = false;
        let mut win2 = false;

        // Idempotent false -> no OS call.
        assert_eq!(
            step_sleep_preventer_refcount(&count, &mut win1, false),
            None
        );
        // Window 1 starts playing: 0 -> 1 acquires OS sleep prevention.
        assert_eq!(
            step_sleep_preventer_refcount(&count, &mut win1, true),
            Some(true)
        );
        assert_eq!(count.load(Ordering::Acquire), 1);
        // Idempotent true -> no duplicate OS call.
        assert_eq!(step_sleep_preventer_refcount(&count, &mut win1, true), None);
        // Window 2 also starts playing: 1 -> 2 keeps OS asserted without redundant call.
        assert_eq!(step_sleep_preventer_refcount(&count, &mut win2, true), None);
        assert_eq!(count.load(Ordering::Acquire), 2);
        // Window 1 pauses/closes: 2 -> 1 must NOT clear OS sleep prevention while Window 2 plays.
        assert_eq!(
            step_sleep_preventer_refcount(&count, &mut win1, false),
            None
        );
        assert_eq!(count.load(Ordering::Acquire), 1);
        // Window 2 pauses/closes: 1 -> 0 releases OS sleep prevention.
        assert_eq!(
            step_sleep_preventer_refcount(&count, &mut win2, false),
            Some(false)
        );
        assert_eq!(count.load(Ordering::Acquire), 0);
    }

    #[test]
    fn macos_cocoa_frame_roundtrips_with_gpui_screen_local_bounds_across_displays() {
        for (sx, sy, sh) in [
            (0.0, 0.0, 900.0),
            (1920.0, -300.0, 1440.0),
            (-1440.0, 200.0, 900.0),
        ] {
            let desired = (320.0_f32, 140.0_f32, 1280.0_f32, 800.0_f32);
            let (cx, cy, cw, ch) = macos_cocoa_frame((sx, sy, sh), desired);
            // Exact inverse matching GPUI `MacWindow::bounds()`.
            let flipped_y = sh - cy - ch;
            let got = (
                (cx - sx) as f32,
                (flipped_y + sy) as f32,
                cw as f32,
                ch as f32,
            );
            assert!((got.0 - desired.0).abs() < 0.01);
            assert!((got.1 - desired.1).abs() < 0.01);
            assert!((got.2 - desired.2).abs() < 0.01);
            assert!((got.3 - desired.3).abs() < 0.01);
        }
    }

    #[test]
    fn native_geometry_helpers_bound_extreme_arithmetic() {
        let frame = macos_cocoa_frame(
            (f64::MAX, f64::MAX, f64::MAX),
            (f32::MAX, f32::MAX, f32::MAX, f32::MAX),
        );
        let (fx, fy, fw, fh) = frame;
        assert!([fx, fy, fw, fh].into_iter().all(|value| value.is_finite()));

        let outer = win32_outer_rect_for_client(
            (f32::MAX, f32::MAX, f32::MAX, f32::MAX),
            f32::MAX,
            (i32::MIN, i32::MIN, i32::MAX, i32::MAX),
            (i32::MIN, i32::MIN, i32::MAX, i32::MAX),
            (i32::MAX, i32::MAX),
        );
        assert!(outer.2 > 0 && outer.3 > 0);
    }

    #[test]
    fn win32_outer_rect_roundtrips_client_bounds_across_dpi_and_asymmetric_frames() {
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            // Custom-titlebar Win32 window: 0px top border, scaled left/right/bottom resize border.
            let side = (8.0 * scale).round() as i32;
            let bottom = (8.0 * scale).round() as i32;
            let cur_cli = (100, 100);
            let cur_w = (1000.0 * scale).round() as i32;
            let cur_h = (700.0 * scale).round() as i32;
            let win_rc = (
                cur_cli.0 - side,
                cur_cli.1,
                cur_cli.0 + cur_w + side,
                cur_cli.1 + cur_h + bottom,
            );
            let cli_rc = (0, 0, cur_w, cur_h);
            for desired in [
                (320.0_f32, 140.0_f32, 1280.0_f32, 800.0_f32),
                (-1600.0_f32, 120.0_f32, 1280.0_f32, 800.0_f32),
            ] {
                let (wx, wy, ww, wh) =
                    win32_outer_rect_for_client(desired, scale, win_rc, cli_rc, cur_cli);
                let got_cli_x = (wx + side) as f32 / scale;
                let got_cli_y = wy as f32 / scale;
                let got_cli_w = (ww - side * 2) as f32 / scale;
                let got_cli_h = (wh - bottom) as f32 / scale;
                assert!((got_cli_x - desired.0).abs() <= 1.0, "scale={scale} x");
                assert!((got_cli_y - desired.1).abs() <= 1.0, "scale={scale} y");
                assert!((got_cli_w - desired.2).abs() <= 1.0, "scale={scale} w");
                assert!((got_cli_h - desired.3).abs() <= 1.0, "scale={scale} h");
            }
        }
    }

    #[test]
    fn webp_metadata_bounds_declared_lengths_and_skips_payloads() {
        use std::io::Cursor;

        // Model sparse input with just the headers. Seeking over the payload
        // succeeds, but any attempt to read its contents would hit EOF.
        for (tag, limit) in [(b"EXIF", 1u32 << 20), (b"ICCP", 4u32 << 20)] {
            let header = |size: u32| {
                let mut data = *b"RIFF\0\0\0\0WEBP....\0\0\0\0";
                let length = 20 + size + (size & 1);
                data[4..8].copy_from_slice(&(length - 8).to_le_bytes());
                data[12..16].copy_from_slice(tag);
                data[16..20].copy_from_slice(&size.to_le_bytes());
                (Cursor::new(data), u64::from(length))
            };
            let (source, length) = header(limit);
            let meta = super::webp_metadata(source.clone(), length).unwrap();
            assert_eq!(meta.has_icc, tag == b"ICCP");
            assert_eq!(
                meta.exif.len(),
                if tag == b"EXIF" { limit as usize } else { 0 }
            );
            assert!(super::webp_metadata(source, length - 1).is_none());
            let (source, length) = header(limit + 1);
            assert!(super::webp_metadata(source, length).is_none());
        }
        let mut truncated = *b"RIFF\x0c\0\0\0WEBPEXIF\xff\xff\xff\xff";
        assert!(super::webp_metadata(Cursor::new(truncated), 20).is_none());
        truncated[16..].copy_from_slice(&1u32.to_le_bytes());
        truncated[4] = 13;
        assert!(super::webp_metadata(Cursor::new(truncated), 21).is_none()); // Missing pad.
    }

    #[test]
    fn network_thumbnail_decode_is_format_and_allocation_bounded() {
        let encode = |width, height| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgba8(width, height)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        let mut bytes = 0;
        assert!(
            decode_remote_thumbnail(&encode(320, 180), &mut |n| {
                bytes = n;
                false
            })
            .is_none()
        );
        assert_eq!(bytes, 320 * 180 * 4);
        let decode_remote_thumbnail = |data: &[u8]| decode_remote_thumbnail(data, &mut |_| true);
        assert!(decode_remote_thumbnail(&encode(2, 3)).is_some());
        assert!(decode_remote_thumbnail(&encode(320, 180)).is_some());
        assert!(decode_remote_thumbnail(&encode(4097, 1)).is_none());
        assert!(decode_remote_thumbnail(&vec![0; (4 << 20) + 1]).is_none());
        assert!(
            decode_remote_thumbnail(b"<svg><image href='http://127.0.0.1/private'/></svg>")
                .is_none()
        );
        assert!(decode_remote_thumbnail(b"\x89PNG\r\n\x1a\ntruncated").is_none());
    }

    #[test]
    fn network_thumbnail_preserves_exif_rotation_after_early_downscale() {
        // Non-square 320x160 image: left half pure red, right half pure blue.
        let img = image::RgbImage::from_fn(320, 160, |x, _y| {
            if x < 160 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        let mut raw_jpeg = Vec::new();
        {
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut raw_jpeg, 95);
            enc.encode_image(&img).unwrap();
        }
        // Inject EXIF Orientation=6 (90 deg CW): 320x160 -> portrait 160x320, top half red, bottom half blue.
        let exif_o6: &[u8] = &[
            0xFF, 0xE1, 0x00, 0x22, b'E', b'x', b'i', b'f', 0x00, 0x00, b'M', b'M', 0x00, 0x2A,
            0x00, 0x00, 0x00, 0x08, 0x00, 0x01, 0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01,
            0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let mut jpeg_o6 = Vec::with_capacity(raw_jpeg.len() + exif_o6.len());
        jpeg_o6.extend_from_slice(&raw_jpeg[..2]);
        jpeg_o6.extend_from_slice(exif_o6);
        jpeg_o6.extend_from_slice(&raw_jpeg[2..]);

        let out =
            decode_remote_thumbnail(&jpeg_o6, &mut |_| true).expect("decode rotated remote jpeg");
        let sz = out.size(0);
        assert_eq!((i32::from(sz.width), i32::from(sz.height)), (160, 320));
        let bytes = out.as_bytes(0).expect("bgra bytes");
        // Top-center pixel (x=80, y=20) must be pure red in BGRA: [B~0, G~0, R~255, A=255].
        let top_px = &bytes[(20 * 160 + 80) * 4..][..4];
        assert!(
            top_px[2] > 220 && top_px[0] < 30 && top_px[3] == 255,
            "expected top pixel red (BGRA), got {top_px:?}"
        );
        // Bottom-center pixel (x=80, y=300) must be pure blue in BGRA: [B~255, G~0, R~0, A=255].
        let bot_px = &bytes[(300 * 160 + 80) * 4..][..4];
        assert!(
            bot_px[0] > 220 && bot_px[2] < 30 && bot_px[3] == 255,
            "expected bottom pixel blue (BGRA), got {bot_px:?}"
        );
    }

    #[test]
    fn thumbnail_fallback_trusts_the_header_and_rotates_straight_bgra() {
        use image::{ImageFormat, ImageReader, Rgba, RgbaImage};
        use std::io::Cursor;

        let pixels = RgbaImage::from_fn(2, 1, |x, _| Rgba([x as u8, 10, 20, 128]));
        let mut png = Cursor::new(Vec::new());
        pixels.write_to(&mut png, ImageFormat::Png).unwrap();
        png.set_position(0);
        let reader = ImageReader::with_format(png, ImageFormat::Jpeg);
        let thumb = super::decode_thumbnail_fallback(reader, 2, || 6).unwrap();
        let size = thumb.size(0);
        assert_eq!((i32::from(size.width), i32::from(size.height)), (1, 2));
        assert_eq!(
            thumb.as_bytes(0).unwrap(),
            &[20, 10, 0, 128, 20, 10, 1, 128]
        );
    }

    #[test]
    fn render_image_from_bgra_preserves_channel_order_and_rejects_bad_buffers() {
        assert!(render_image_from_bgra(0, 1, vec![]).is_none());
        assert!(render_image_from_bgra(2, 2, vec![0; 12]).is_none());
        assert!(render_image_from_bgra(1, 1, vec![0; 5]).is_none());
        assert!(render_image_from_bgra(u32::MAX, u32::MAX, vec![]).is_none());
        let bgra = vec![
            10, 20, 240, 255, // red-dominant BGRA pixel
            240, 20, 10, 255, // blue-dominant BGRA pixel
        ];
        let img = render_image_from_bgra(2, 1, bgra.clone()).expect("valid 2x1 bgra");
        let sz = img.size(0);
        assert_eq!((i32::from(sz.width), i32::from(sz.height)), (2, 1));
        assert_eq!(img.as_bytes(0).expect("bgra bytes"), bgra.as_slice());
    }

    #[test]
    fn touchscreen_pinch_tracks_distance_without_crossing_gestures() {
        use gpui::TouchPhase::{Ended, Moved, Started};
        let (tx, mut rx) = futures::channel::mpsc::channel(0);
        let mut zoom = super::TouchZoom { baseline: None, tx };
        let at = gpui::point(gpui::px(12.), gpui::px(36.));
        zoom.sample(1, 120, Started, at);
        zoom.sample(1, 180, Moved, at);
        zoom.sample(1, 160, Moved, at); // queue full
        let first = rx.try_recv().unwrap();
        assert_eq!((first.position, first.delta), (at, 0.5));
        zoom.sample(1, 90, Ended, at);
        assert_eq!(rx.try_recv().unwrap().delta, -0.5);
        zoom.sample(1, 100, Moved, at);
        zoom.sample(2, 300, Moved, at);
        zoom.sample(2, 0, Moved, at);
        zoom.sample(2, 150, Moved, at);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn safe_mode_dialog_response_mappings_cover_all_buttons() {
        use super::SafeModePromptChoice;

        assert_eq!(
            super::macos_alert_response_to_choice(1000),
            SafeModePromptChoice::SafeMode
        );
        assert_eq!(
            super::macos_alert_response_to_choice(1001),
            SafeModePromptChoice::NormalRetry
        );
        assert_eq!(
            super::macos_alert_response_to_choice(1002),
            SafeModePromptChoice::Quit
        );
        assert_eq!(
            super::macos_alert_response_to_choice(-1000),
            SafeModePromptChoice::Quit
        );

        assert_eq!(
            super::win32_messagebox_result_to_choice(6),
            SafeModePromptChoice::SafeMode
        );
        assert_eq!(
            super::win32_messagebox_result_to_choice(7),
            SafeModePromptChoice::NormalRetry
        );
        assert_eq!(
            super::win32_messagebox_result_to_choice(2),
            SafeModePromptChoice::Quit
        );
        assert_eq!(
            super::win32_messagebox_result_to_choice(0),
            SafeModePromptChoice::Quit
        );
    }

    #[test]
    fn safe_mode_prompt_and_conflict_copy_include_required_guidance() {
        use iris_core::locale::UiLocale;

        for locale in [UiLocale::ZhHans, UiLocale::En] {
            let prompt = super::safe_mode_prompt_copy(2, locale);
            assert!(prompt.macos_body.contains("Shift"));
            assert!(prompt.macos_body.contains("--safe-mode"));
            assert!(prompt.macos_body.contains('2'));
            assert!(prompt.windows_body.contains("Shift"));
            assert!(prompt.windows_body.contains("--safe-mode"));
            assert!(prompt.windows_body.contains('2'));
            assert!(!prompt.safe_mode_btn.is_empty());
            assert!(!prompt.normal_retry_btn.is_empty());
            assert!(!prompt.quit_btn.is_empty());

            let conflict = super::safe_mode_conflict_copy(locale);
            assert!(!conflict.title.is_empty());
            assert!(!conflict.body.is_empty());
            assert!(!conflict.ok_btn.is_empty());
        }
        let zh = super::safe_mode_prompt_copy(3, UiLocale::ZhHans);
        assert_eq!(zh.safe_mode_btn, "以安全模式打开");
        assert_eq!(zh.normal_retry_btn, "正常启动");
        assert_eq!(zh.quit_btn, "退出");
        let en = super::safe_mode_prompt_copy(3, UiLocale::En);
        assert_eq!(en.safe_mode_btn, "Open in Safe Mode");
        assert_eq!(en.normal_retry_btn, "Start Normally");
        assert_eq!(en.quit_btn, "Quit");
    }

    #[test]
    fn filter_relaunch_args_strips_safe_mode_flag_only_before_double_dash() {
        use std::ffi::OsString;

        let filter = |items: &[&str]| -> Vec<String> {
            super::filter_relaunch_args(items.iter().map(OsString::from))
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect()
        };

        assert_eq!(filter(&[]), Vec::<String>::new());
        assert_eq!(filter(&["--safe-mode"]), Vec::<String>::new());
        assert_eq!(
            filter(&["--safe-mode", "/tmp/video.mkv"]),
            vec!["/tmp/video.mkv"]
        );
        assert_eq!(
            filter(&["/tmp/a.mp4", "--safe-mode", "/tmp/b.mp4"]),
            vec!["/tmp/a.mp4", "/tmp/b.mp4"]
        );
        assert_eq!(
            filter(&["--safe-mode", "--", "--safe-mode"]),
            vec!["--", "--safe-mode"]
        );
        assert_eq!(filter(&["--safe-mode", "--"]), Vec::<String>::new());
    }

    #[test]
    fn valid_window_bounds_request_accepts_compact_workbench_sizes_and_rejects_under_min() {
        let min_w = iris_api::workbench_view::WORKBENCH_MIN_WIDTH as f32;
        let min_h = iris_api::workbench_view::WORKBENCH_MIN_HEIGHT as f32;
        // Compact custom workbench initial_size (e.g. 240x120, 240x240, 360x220) must be allowed.
        assert!(super::valid_window_bounds_request(
            false, 100., 100., min_w, min_h
        ));
        assert!(super::valid_window_bounds_request(
            false, 100., 100., 240., 240.
        ));
        assert!(super::valid_window_bounds_request(
            false, -1600., 80., 360., 220.
        ));
        // Below workbench minimum, fullscreen, or non-finite bounds must be rejected.
        assert!(!super::valid_window_bounds_request(
            false,
            100.,
            100.,
            min_w - 1.,
            min_h
        ));
        assert!(!super::valid_window_bounds_request(
            false,
            100.,
            100.,
            min_w,
            min_h - 1.
        ));
        assert!(!super::valid_window_bounds_request(
            true, 100., 100., 640., 480.
        ));
        assert!(!super::valid_window_bounds_request(
            false,
            f32::NAN,
            100.,
            640.,
            480.
        ));
        assert!(!super::valid_window_bounds_request(
            false,
            100.,
            100.,
            f32::INFINITY,
            480.
        ));
    }

    #[test]
    fn subtitle_drop_detection_accepts_only_subtitle_files() {
        assert!(super::is_subtitle_drop(&[
            "a.srt".to_string(),
            "b.ass".to_string()
        ]));
        assert!(!super::is_subtitle_drop(&["a.mp4".to_string()]));
        assert!(!super::is_subtitle_drop(&Vec::<String>::new()));
    }

    #[test]
    fn decode_audio_cover_bytes_decodes_valid_png_tiff_and_rejects_corrupt_or_unsupported() {
        let mut png = Vec::new();
        let img = image::RgbaImage::from_pixel(32, 20, image::Rgba([220, 40, 20, 255]));
        image::DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let cover = decode_audio_cover_bytes(&png).expect("valid PNG cover");
        assert_eq!(cover.display_size, (32, 20));
        assert_eq!(
            cover.image.size(0),
            gpui::size(gpui::DevicePixels(32), gpui::DevicePixels(20))
        );

        let mut tiff = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut tiff),
                image::ImageFormat::Tiff,
            )
            .unwrap();
        assert!(iris_core::audio_cover::is_supported_cover_image_magic(
            &tiff
        ));
        let tiff_cover = decode_audio_cover_bytes(&tiff).expect("valid TIFF cover");
        assert_eq!(tiff_cover.display_size, (32, 20));

        assert!(decode_audio_cover_bytes(&[]).is_none());
        assert!(decode_audio_cover_bytes(b"not an image").is_none());
        assert!(
            decode_audio_cover_bytes(b"BM\x36\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00")
                .is_none()
        );
    }

    #[test]
    fn resolve_window_border_colorref_contrasts_dark_oled_light_and_hides_in_fullscreen() {
        use crate::theme::ThemeTokens;
        use iris_core::settings::UiSize;

        let graphite = ThemeTokens::resolve_scaled("graphite", None, UiSize::default());
        let oled = ThemeTokens::resolve_scaled("oled", None, UiSize::default());
        let daylight = ThemeTokens::resolve_scaled("daylight", None, UiSize::default());

        // Graphite `line_strong` (#3A3F46) -> COLORREF 0x00BBGGRR = 0x00463F3A.
        assert_eq!(
            super::resolve_window_border_colorref(&graphite, false),
            0x0046_3F3A
        );
        // OLED `line_strong` (#343A45) -> COLORREF 0x00453A34 (distinct from #000000 background).
        assert_eq!(
            super::resolve_window_border_colorref(&oled, false),
            0x0045_3A34
        );
        assert_ne!(super::resolve_window_border_colorref(&oled, false), 0);
        // Daylight `line_strong` (#BFC6D1) -> COLORREF 0x00D1C6BF.
        assert_eq!(
            super::resolve_window_border_colorref(&daylight, false),
            0x00D1_C6BF
        );
        // Fullscreen always suppresses the DWM border (`DWMWA_COLOR_NONE`).
        assert_eq!(
            super::resolve_window_border_colorref(&graphite, true),
            super::DWM_BORDER_COLOR_NONE
        );

        // Transparent `line_strong` falls back to `line`, then `DWM_BORDER_COLOR_DEFAULT`.
        let mut custom = oled;
        custom.line_strong = gpui::rgba(0x0000_0000);
        assert_eq!(
            super::resolve_window_border_colorref(&custom, false),
            0x0030_2824
        );
        custom.line = gpui::rgba(0x0000_0000);
        assert_eq!(
            super::resolve_window_border_colorref(&custom, false),
            super::DWM_BORDER_COLOR_DEFAULT
        );
    }
}
