//! AppKit pasteboard publication. Prepare a complete PNG or NSURL before
//! touching the previous contents, then recheck the change count.
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

use cocoa::base::{BOOL, YES, id, nil};
use cocoa::foundation::NSString;
use image::{DynamicImage, RgbaImage};
use iris_core::settings::ScreenshotFormat;
use objc::{class, msg_send, sel, sel_impl};

use super::{CFRelease, CFURLCreateFromFileSystemRepresentation, imageio};
use crate::platform::photo_transfer::{Target, encode};

fn rgba(mut image: RgbaImage) -> DynamicImage {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    DynamicImage::ImageRgba8(image)
}

pub(in crate::platform) fn native_rgba(pixels: &imageio::PhotoPixels) -> Option<DynamicImage> {
    Some(rgba(imageio::straight_bgra(pixels)?))
}

pub(in crate::platform) fn decode_rgba(bytes: &[u8]) -> Option<DynamicImage> {
    Some(rgba(imageio::transfer_bgra(bytes)?))
}

pub(crate) enum ClipboardData {
    Image(Vec<u8>),
    File(PathBuf),
}

impl ClipboardData {
    pub(crate) fn image(image: &RgbaImage) -> Option<Self> {
        Some(Self::Image(encode(image, ScreenshotFormat::Png)?))
    }

    pub(crate) fn file(path: &Path) -> Option<Self> {
        (path.is_absolute() && !path.as_os_str().as_bytes().contains(&0))
            .then(|| Self::File(path.to_owned()))
    }
}

fn with_board<T>(target: &Target, use_board: impl FnOnce(id) -> Option<T>) -> Option<T> {
    // SAFETY: callers run synchronously on the AppKit UI thread. No borrowed
    // Objective-C object escapes the scope of this autorelease pool.
    objc::rc::autoreleasepool(|| unsafe {
        let board: id = match target {
            Target::Desktop => msg_send![class!(NSPasteboard), generalPasteboard],
            #[cfg(feature = "devtools")]
            Target::Isolated { name, .. } => {
                let name = NSString::alloc(nil).init_str(name);
                let board: id = msg_send![class!(NSPasteboard), pasteboardWithName: name];
                let actual: id = msg_send![board, name];
                let same: BOOL = msg_send![actual, isEqualToString: name];
                let _: () = msg_send![name, release];
                if same != YES {
                    return None;
                }
                board
            }
        };
        if board == nil {
            return None;
        }
        use_board(board)
    })
}

fn count(board: id) -> u64 {
    // SAFETY: valid NSPasteboard supplied by with_board.
    let revision: isize = unsafe { msg_send![board, changeCount] };
    revision as u64
}

pub(in crate::platform) fn revision(target: &Target) -> Option<u64> {
    with_board(target, |board| Some(count(board)))
}

pub(in crate::platform) fn publish(
    target: &Target,
    revision: u64,
    _window: &gpui::Window,
    content: ClipboardData,
) -> bool {
    // SAFETY: NSData copies the PNG. NSArray retains the pasteboard item or
    // toll-free bridged CFURL while writeObjects serializes it synchronously.
    with_board(target, |board| unsafe {
        let objects: id = match content {
            ClipboardData::Image(bytes) => {
                let data: id =
                    msg_send![class!(NSData), dataWithBytes: bytes.as_ptr() length: bytes.len()];
                if data == nil {
                    return None;
                }
                let item: id = msg_send![class!(NSPasteboardItem), new];
                let png = NSString::alloc(nil).init_str("public.png");
                let ok: BOOL = msg_send![item, setData: data forType: png];
                let _: () = msg_send![png, release];
                if ok != YES {
                    let _: () = msg_send![item, release];
                    return None;
                }
                let items: id = msg_send![class!(NSArray), arrayWithObject: item];
                let _: () = msg_send![item, release];
                items
            }
            ClipboardData::File(path) => {
                let bytes = path.as_os_str().as_bytes();
                let url = CFURLCreateFromFileSystemRepresentation(
                    ptr::null(),
                    bytes.as_ptr(),
                    bytes.len() as isize,
                    false,
                );
                if url.is_null() {
                    return None;
                }
                let items: id = msg_send![class!(NSArray), arrayWithObject: url as id];
                CFRelease(url);
                items
            }
        };
        if objects == nil || count(board) != revision {
            return None;
        }
        let _: isize = msg_send![board, clearContents];
        let ok: BOOL = msg_send![board, writeObjects: objects];
        Some(ok == YES)
    })
    .unwrap_or(false)
}
