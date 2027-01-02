//! Prepare pixels on the worker. Only the final native pasteboard handoff
//! needs the GPUI window. Never pass through the source file's metadata.
use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use image::{DynamicImage, ImageEncoder as _, RgbaImage};
use iris_core::geometry::OrientationTransform;
use iris_core::photo::transfer::LocalPhoto;
use iris_core::settings::ScreenshotFormat;

use super::PhotoPixels;
#[cfg(target_os = "macos")]
use super::macos::photo_transfer as native;
#[cfg(target_os = "windows")]
use super::windows::photo_transfer as native;
pub(crate) use native::ClipboardData;

pub(crate) enum Target {
    Desktop,
    #[cfg(feature = "devtools")]
    Isolated {
        profile: PathBuf,
        #[cfg(target_os = "macos")]
        name: String,
    },
}

pub(crate) fn screenshot_directory(target: Option<Target>, custom: &str) -> Option<PathBuf> {
    let dir = match target? {
        Target::Desktop if custom.is_empty() => super::default_screenshot_dir(),
        Target::Desktop => PathBuf::from(custom),
        #[cfg(feature = "devtools")]
        Target::Isolated { profile, .. } => profile.join("Screenshots"),
    };
    dir.is_absolute().then_some(dir)
}

impl Target {
    pub(crate) fn resolve() -> Option<Self> {
        if std::env::var_os("IRIS_TEST_VAULT").is_some() {
            #[cfg(feature = "devtools")]
            return isolated_target();
            #[cfg(not(feature = "devtools"))]
            return None;
        }
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if std::env::var_os("IRIS_CONTROL").is_some() {
            return None;
        }
        Some(Self::Desktop)
    }
}

#[cfg(any(test, feature = "devtools"))]
fn profile_nonce(folder: &str) -> Option<&str> {
    let (nonce, suffix) = folder
        .strip_prefix("iris-transfer-")?
        .split_at_checked(36)?;
    if !suffix.starts_with('-') || suffix.len() < 2 {
        return None;
    }
    nonce
        .bytes()
        .enumerate()
        .all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'A'..=b'F').contains(&b),
        })
        .then_some(nonce)
}

/// There is no test command for writing a clipboard or choosing a path.
/// A disposable profile selects a fresh, fixed-prefix pasteboard and a fixed
/// export subfolder. Invalid or incomplete test configuration fails closed.
#[cfg(feature = "devtools")]
fn isolated_target() -> Option<Target> {
    if std::env::var_os("IRIS_CONTROL")?.is_empty() {
        return None;
    }
    let settings = PathBuf::from(std::env::var_os("IRIS_SETTINGS")?);
    let vault = PathBuf::from(std::env::var_os("IRIS_TEST_VAULT")?);
    let profile = settings.parent()?;
    if !profile.is_absolute()
        || settings != profile.join("settings.conf")
        || vault != profile.join("vault.json")
    {
        return None;
    }
    #[cfg(target_os = "macos")]
    let nonce = profile_nonce(profile.file_name()?.to_str()?)?;
    #[cfg(windows)]
    if profile_nonce(profile.file_name()?.to_str()?).is_none()
        || std::env::var("GITHUB_ACTIONS").ok()? != "true"
        || std::env::var("RUNNER_ENVIRONMENT").ok()? != "github-hosted"
        || std::env::var("RUNNER_OS").ok()? != "Windows"
    {
        return None;
    }
    Some(Target::Isolated {
        profile: profile.to_owned(),
        #[cfg(target_os = "macos")]
        name: format!("org.iris.tests.photo259.{nonce}"),
    })
}

/// Recheck the selected file after dispatch or COM activation. Keep the verified
/// handle through the native call (Windows denies both writes and replacement).
pub(super) fn with_desktop_photo(
    source: &LocalPhoto,
    cancelled: &AtomicBool,
    publish: impl FnOnce() -> bool,
) -> bool {
    if cancelled.load(Ordering::Acquire) {
        return false;
    }
    let Ok(_original) = source.open() else {
        return false;
    };
    !cancelled.load(Ordering::Acquire) && publish()
}

pub(crate) struct Clipboard {
    target: Target,
    revision: u64,
}

impl Clipboard {
    pub(crate) fn snapshot() -> Option<Self> {
        let target = Target::resolve()?;
        let revision = native::revision(&target)?;
        Some(Self { target, revision })
    }

    pub(crate) fn publish(self, window: &gpui::Window, data: ClipboardData) -> bool {
        native::publish(&self.target, self.revision, window, data)
    }
}

/// Read exactly this version of the file. Never upscale a cached thumbnail,
/// even when the viewport itself fits a scaled-down photo.
pub(crate) fn pixels(
    source: &LocalPhoto,
    full: Option<&PhotoPixels>,
    view: OrientationTransform,
    cancelled: &AtomicBool,
) -> Option<RgbaImage> {
    let mut image = if let Some(full) = full.filter(|p| p.size == p.source && !p.embedded_preview())
    {
        native::native_rgba(full)?
    } else {
        // General-purpose decoders can silently return a thumbnail IFD for RAW.
        // Never substitute one for a verified full-size surface.
        if iris_core::photo::is_preview_format(source.path()) {
            return None;
        }
        let mut file = source.open().ok()?;
        let length = file.metadata().ok()?.len();
        if length > 256 << 20 {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(length as usize).ok()?;
        bytes.resize(length as usize, 0);
        for chunk in bytes.chunks_mut(128 << 10) {
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            file.read_exact(chunk).ok()?;
        }
        #[cfg(target_os = "macos")]
        let native = native::decode_rgba(&bytes);
        #[cfg(windows)]
        let native = None;
        native.or_else(|| decode_rgba(&bytes, image::guess_format(&bytes).ok()?))?
    };
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    image.apply_orientation(image::metadata::Orientation::from_exif(
        view.to_exif_orientation() as u8,
    )?);
    Some(image.into_rgba8())
}

fn decode_rgba(bytes: &[u8], format: image::ImageFormat) -> Option<DynamicImage> {
    let (mut image, orientation) =
        super::decode_image_bytes(bytes, format, super::MAX_SOURCE_DIM, 200 << 20, |_| true)?;
    image.apply_orientation(orientation);
    Some(image)
}

/// Decode an image supplied by a plugin under a strict size, format, dimension, and allocation cap.
pub(crate) fn decode_clipboard_image(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.is_empty() || bytes.len() > 8 << 20 {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP) {
        return None;
    }
    let (mut image, orientation) =
        super::decode_image_bytes(bytes, format, 4096, 64 << 20, |_| true)?;
    image.apply_orientation(orientation);
    Some(image.into_rgba8())
}

/// Safely reads and decodes a freshly saved mpv screenshot (PNG, JPEG, or WebP)
/// without following symlinks/reparse points and honoring cancellation.
pub(crate) fn decode_saved_screenshot(path: &Path, cancelled: &AtomicBool) -> Option<RgbaImage> {
    if cancelled.load(Ordering::Acquire) || !path.is_absolute() {
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        opts.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
    }
    if !meta.is_file() {
        return None;
    }
    let length = meta.len();
    if length == 0 || length > 256 << 20 {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length as usize).ok()?;
    bytes.resize(length as usize, 0);
    for chunk in bytes.chunks_mut(128 << 10) {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        file.read_exact(chunk).ok()?;
    }
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let format = image::guess_format(&bytes).ok()?;
    if !matches!(
        format,
        image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP
    ) {
        return None;
    }
    let rgba = decode_rgba(&bytes, format)?.into_rgba8();
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    Some(rgba)
}

pub(crate) fn encode(image: &RgbaImage, format: ScreenshotFormat) -> Option<Vec<u8>> {
    use image::ExtendedColorType::{Rgb8, Rgba8};
    use image::codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder};
    let (w, h) = image.dimensions();
    let mut out = Vec::new();
    match format {
        ScreenshotFormat::Png => PngEncoder::new(&mut out).write_image(image, w, h, Rgba8),
        ScreenshotFormat::Webp => {
            WebPEncoder::new_lossless(&mut out).write_image(image, w, h, Rgba8)
        }
        ScreenshotFormat::Jpg => {
            // JPEG has no alpha channel. Flatten against white, without
            // making the RGB of a fully transparent pixel visible.
            let rgb = image::RgbImage::from_fn(w, h, |x, y| {
                let [r, g, b, a] = image[(x, y)].0;
                image::Rgb([r, g, b].map(|c| {
                    let alpha = u32::from(a);
                    ((u32::from(c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
                }))
            });
            JpegEncoder::new_with_quality(&mut out, 94).write_image(&rgb, w, h, Rgb8)
        }
    }
    .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests;
