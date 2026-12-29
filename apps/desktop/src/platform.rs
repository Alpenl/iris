//! Per-platform window creation. All controls use the same GPUI tree.
#[cfg(all(feature = "devtools", target_os = "macos"))]
pub(crate) mod macos_input;
#[cfg(all(feature = "devtools", target_os = "macos"))]
pub(crate) mod macos_probe;
#[cfg(all(feature = "devtools", target_os = "macos"))]
pub(crate) mod macos_sample;

#[cfg(target_os = "macos")]
mod macos_surface;
mod video;
pub(crate) use video::Video;

#[cfg(feature = "devtools")]
pub(crate) fn simulate(mode: &str) -> bool {
    std::env::var_os("IRIS_PROBE_OUTPUT").as_deref() == Some(std::ffi::OsStr::new(mode))
}

use gpui::{Application, TitlebarOptions, WindowOptions, point, px, size};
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
    Ok(Application::with_platform(platform))
}

pub const TITLE_INSET: f32 = if cfg!(target_os = "macos") {
    86.0
} else {
    12.0
};
pub const TITLE_HEIGHT: f32 = if cfg!(target_os = "windows") {
    32.0
} else {
    36.0
};

pub fn options(cx: &gpui::App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(gpui::WindowBounds::centered(
            None,
            size(px(960.), px(630.)),
            cx,
        )),
        window_min_size: Some(size(px(430.), px(280.))),
        app_id: Some("io.github.alpenl.iris.next.dev".to_owned()),
        titlebar: Some(TitlebarOptions {
            title: Some("Iris Next".into()),
            appears_transparent: cfg!(target_os = "macos"),
            traffic_light_position: cfg!(target_os = "macos").then(|| point(px(12.), px(11.))),
        }),
        ..Default::default()
    }
}
