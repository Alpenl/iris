//! Small native window, power, gesture, media-key and thumbnail helpers,
//! isolated by operating system.

mod file_associations;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

pub(crate) use file_associations::{
    FileAssociationStatus, FileAssociationSupport, file_association_status,
    file_association_support, open_default_apps_settings, register_file_associations,
    unregister_file_associations,
};

#[cfg(target_os = "macos")]
pub(crate) use macos::{
    MediaKeyBridge, PinchMonitor, SleepPreventer, begin_window_drag, is_cursor_inside_window,
    is_window_maximized, set_always_on_top, sync_app_menus, sync_fullscreen_shell,
    sync_traffic_lights, sync_window_appearance, titlebar_double_click, toggle_fullscreen,
    toggle_maximize,
};
#[cfg(any(debug_assertions, feature = "devtools"))]
#[cfg(target_os = "macos")]
pub(crate) use macos::{snapshot_window, synth_mouse};
#[cfg(target_os = "windows")]
pub(crate) use windows::{
    MediaKeyBridge, PinchMonitor, SleepPreventer, begin_window_drag, is_cursor_inside_window,
    is_window_maximized, pipe, set_always_on_top, sync_app_menus, sync_fullscreen_shell,
    sync_traffic_lights, sync_window_appearance, titlebar_double_click, toggle_fullscreen,
    toggle_maximize,
};
#[cfg(any(debug_assertions, feature = "devtools"))]
#[cfg(target_os = "windows")]
pub(crate) use windows::{snapshot_window, synth_mouse};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::RenderImage;
use image::ImageDecoder as _;
use iris_core::locale::UiLocale;

pub(crate) const IS_MACOS: bool = cfg!(target_os = "macos");

pub(crate) const fn reveal_in_file_manager_label(locale: UiLocale) -> &'static str {
    if IS_MACOS {
        locale.pick("在访达中显示", "Reveal in Finder")
    } else {
        locale.pick("在资源管理器中显示", "Show in Explorer")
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

#[derive(Clone, Copy, Debug)]
pub(crate) struct PinchEvent {
    pub(crate) delta: f64,
    pub(crate) position: [f64; 2],
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MediaKey {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    Seek(f64),
}

pub(crate) struct NowPlaying<'a> {
    pub(crate) title: std::borrow::Cow<'a, str>,
    pub(crate) is_video: bool,
    pub(crate) state: &'a iris_core::player::PlaybackState,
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

/// Decodes a compact straight-BGRA `RenderImage` thumbnail entirely in memory.
pub(crate) fn decode_thumbnail(path: &Path, max_dim: u32) -> Option<Arc<RenderImage>> {
    let max_dim = max_dim.clamp(1, 2048);
    #[cfg(target_os = "macos")]
    if let Some(img) = macos::decode_thumbnail_imageio(path, max_dim) {
        return Some(img);
    }
    #[cfg(target_os = "windows")]
    if let Some(img) = windows::decode_thumbnail_wic(path, max_dim) {
        return Some(img);
    }
    decode_thumbnail_fallback(path, max_dim)
}

const MAX_SOURCE_DIM: u32 = 16_384;

fn valid_thumbnail_source(width: u64, height: u64) -> bool {
    let limit = u64::from(MAX_SOURCE_DIM);
    (1..=limit).contains(&width) && (1..=limit).contains(&height) && width * height <= 100_000_000
}

/// Bounded cross-platform thumbnail decoder fallback with EXIF orientation support.
fn decode_thumbnail_fallback(path: &Path, max_dim: u32) -> Option<Arc<RenderImage>> {
    const MAX_BYTES: u64 = 128 * 1024 * 1024;
    let mut reader = image::ImageReader::open(path).ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_BYTES);
    limits.max_image_width = Some(MAX_SOURCE_DIM);
    limits.max_image_height = Some(MAX_SOURCE_DIM);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if !valid_thumbnail_source(width.into(), height.into()) {
        return None;
    }
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let img = image::DynamicImage::from_decoder(decoder).ok()?;
    let thumb = apply_exif_orientation(
        img.thumbnail(max_dim, max_dim),
        iris_core::photo::exif_orientation(path),
    );
    let mut rgba = thumb.into_rgba8();
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2); // GPUI RenderImage expects straight BGRA.
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
}

/// Network thumbnails never become native file paths or GPU-loaded URLs.
pub(crate) fn decode_remote_thumbnail(bytes: &[u8]) -> Option<Arc<RenderImage>> {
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
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 << 20);
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
    decoded.apply_orientation(orientation);
    let mut rgba = decoded.thumbnail(64, 64).into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
}

pub(crate) fn apply_exif_orientation(
    img: image::DynamicImage,
    orientation: u16,
) -> image::DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

#[cfg(test)]
mod tests {
    use super::decode_remote_thumbnail;
    #[test]
    fn network_thumbnail_decode_is_format_and_allocation_bounded() {
        let encode = |width, height| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgba8(width, height)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        assert!(decode_remote_thumbnail(&encode(2, 3)).is_some());
        assert!(decode_remote_thumbnail(&encode(4097, 1)).is_none());
        assert!(decode_remote_thumbnail(&vec![0; (4 << 20) + 1]).is_none());
        assert!(
            decode_remote_thumbnail(b"<svg><image href='http://127.0.0.1/private'/></svg>")
                .is_none()
        );
        assert!(decode_remote_thumbnail(b"\x89PNG\r\n\x1a\ntruncated").is_none());
    }
}
