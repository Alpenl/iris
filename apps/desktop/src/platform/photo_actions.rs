//! Native photo actions deliberately expose no arbitrary-path delete API.
//! Only decoded, still-current local photos may reach a system operation.
#[cfg(any(test, target_os = "linux"))]
mod linux;
#[cfg(target_os = "linux")]
use linux as native;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as native;
#[cfg(target_os = "windows")]
mod win32;
#[cfg(target_os = "windows")]
use win32 as native;

pub(crate) mod capture;
mod clipboard;
#[cfg(any(test, target_os = "windows"))]
mod formats;
mod pixels;
#[cfg(any(test, target_os = "windows"))]
mod recycle;
mod save;
mod source;
#[cfg(test)]
mod tests;

pub(crate) use clipboard::Clipboard;
pub(crate) use save::png;
pub(crate) use source::Photo;

use iris_base::rt::CancelToken;

/// Platform capability split: macOS/Windows support file clipboard, wallpaper,
/// and system trash; Linux supports freedesktop XDG Trash while leaving file
/// clipboard and compositor-dependent wallpaper explicitly disabled.
pub(crate) const HAS_SYSTEM_ACTIONS: bool = cfg!(any(target_os = "macos", target_os = "windows"));
pub(crate) const CAN_TRASH: bool = cfg!(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux"
));

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod native {
    use super::{CancelToken, Photo};

    pub(super) fn trash(_: &Photo, _: &CancelToken) -> bool {
        false
    }

    pub(super) fn wallpaper(_: &Photo, _: &CancelToken) -> bool {
        false
    }

    pub(super) fn clipboard_epoch() -> Option<u64> {
        None
    }

    pub(super) struct Payload(gpui::Image);

    impl Payload {
        pub(super) fn pixels(png: Vec<u8>, _: u32, _: u32, _: &[u8]) -> Option<Self> {
            Some(Self(gpui::Image::from_bytes(gpui::ImageFormat::Png, png)))
        }

        pub(super) fn file(_: &Photo) -> Option<Self> {
            None
        }

        pub(super) fn publish(
            self,
            source: Option<&Photo>,
            token: &CancelToken,
            _: u64,
            _: &gpui::Window,
            cx: &mut gpui::App,
        ) -> bool {
            if token.is_cancelled() || source.is_some_and(|photo| photo.verify(token).is_err()) {
                return false;
            }
            cx.write_to_clipboard(gpui::ClipboardItem::new_image(&self.0));
            true
        }
    }
}

pub(crate) fn clipboard_epoch() -> Option<u64> {
    native::clipboard_epoch()
}

impl Photo {
    pub(crate) fn can_trash(&self) -> bool {
        CAN_TRASH
    }

    pub(crate) fn can_set_wallpaper(&self) -> bool {
        HAS_SYSTEM_ACTIONS && matches!(self.extension(), "jpg" | "jpeg" | "png")
    }

    /// Called only after a separate interactive confirmation. The system
    /// callback performs a final identity check at the handoff boundary.
    pub(crate) fn trash(&self, cancel: &CancelToken) -> bool {
        self.can_trash() && self.apply(cancel, native::trash)
    }

    /// NSWorkspace requires a main-thread call.
    pub(crate) fn wallpaper(&self, cancel: &CancelToken) -> bool {
        self.can_set_wallpaper() && self.apply(cancel, native::wallpaper)
    }
}
