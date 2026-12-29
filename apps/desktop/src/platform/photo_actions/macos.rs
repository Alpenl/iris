use super::{CancelToken, Photo};
use objc::{
    class, msg_send,
    rc::{StrongPtr, autoreleasepool},
    runtime::{BOOL, NO, Object, YES},
    sel, sel_impl,
};
use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path, ptr};

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    static NSURLVolumeIsLocalKey: *mut Object;
}

type Id = *mut Object;

fn with_local_url(path: &Path, perform: impl FnOnce(Id) -> bool) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: the path remains NUL-terminated and live through NSURL creation.
    // All autoreleased NSURL and NSNumber objects stay inside the pool.
    autoreleasepool(|| unsafe {
        let url: Id = msg_send![class!(NSURL),
            fileURLWithFileSystemRepresentation:path.as_ptr()
            isDirectory:NO relativeToURL:ptr::null_mut::<Object>()];
        if url.is_null() {
            return false;
        }
        let mut local: Id = ptr::null_mut();
        let read: BOOL = msg_send![url, getResourceValue:&raw mut local
            forKey:NSURLVolumeIsLocalKey error:ptr::null_mut::<Id>()];
        if read != YES || local.is_null() {
            return false;
        }
        let here: BOOL = msg_send![local, boolValue];
        here == YES && perform(url)
    })
}

pub(super) fn local_volume(path: &Path) -> bool {
    with_local_url(path, |_| true)
}

pub(super) fn trash(photo: &Photo, cancel: &CancelToken) -> bool {
    // SAFETY: a dedicated file manager belongs to this worker. The URL is
    // held by the enclosing pool. Never call removeItem on failure.
    with_local_url(photo.path(), |url| unsafe {
        let manager = StrongPtr::new(msg_send![class!(NSFileManager), new]);
        let mut resulting_url: Id = ptr::null_mut();
        if (*manager).is_null() || photo.verify(cancel).is_err() {
            return false;
        }
        let result: BOOL = msg_send![*manager, trashItemAtURL:url
            resultingItemURL:&raw mut resulting_url error:ptr::null_mut::<Id>()];
        result == YES && !resulting_url.is_null()
    })
}

pub(super) fn wallpaper(photo: &Photo, cancel: &CancelToken) -> bool {
    // SAFETY: NSWorkspace and NSScreen stay on the AppKit main thread and
    // all arguments are live through the synchronous request.
    with_local_url(photo.path(), |url| unsafe {
        let main: BOOL = msg_send![class!(NSThread), isMainThread];
        if main != YES {
            return false;
        }
        let screen: Id = msg_send![class!(NSScreen), mainScreen];
        let workspace: Id = msg_send![class!(NSWorkspace), sharedWorkspace];
        let options: Id = msg_send![class!(NSDictionary), dictionary];
        if screen.is_null()
            || workspace.is_null()
            || options.is_null()
            || photo.verify(cancel).is_err()
        {
            return false;
        }
        let set: BOOL = msg_send![workspace, setDesktopImageURL:url
            forScreen:screen options:options error:ptr::null_mut::<Id>()];
        set == YES
    })
}

pub(super) fn clipboard_epoch() -> Option<u64> {
    // SAFETY: only called on GPUI's foreground thread. No pasteboard content
    // is accessed while observing the change counter.
    autoreleasepool(|| unsafe {
        let board: Id = msg_send![class!(NSPasteboard), generalPasteboard];
        if board.is_null() {
            return None;
        }
        let generation: isize = msg_send![board, changeCount];
        u64::try_from(generation).ok()
    })
}

pub(super) enum Payload {
    Png(Vec<u8>),
    File,
}

impl Payload {
    pub(super) fn pixels(png: Vec<u8>, _: u32, _: u32, _: &[u8]) -> Option<Self> {
        Some(Self::Png(png))
    }

    pub(super) fn file(_: &Photo) -> Option<Self> {
        Some(Self::File)
    }

    pub(super) fn publish(
        self,
        photo: Option<&Photo>,
        token: &CancelToken,
        expected: u64,
        _: &gpui::Window,
        _: &mut gpui::App,
    ) -> bool {
        // SAFETY: NSArray retains its single item inside the enclosing pool.
        // NSData copies the PNG and only the explicit file path receives NSURL.
        let write = |url: Id| unsafe {
            let main: BOOL = msg_send![class!(NSThread), isMainThread];
            if main != YES {
                return false;
            }
            let board: Id = msg_send![class!(NSPasteboard), generalPasteboard];
            if board.is_null() {
                return false;
            }
            let items: Id = match self {
                Self::Png(bytes) => {
                    let data: Id = msg_send![class!(NSData), dataWithBytes:bytes.as_ptr()
                        length:bytes.len()];
                    let kind: Id =
                        msg_send![class!(NSString), stringWithUTF8String:c"public.png".as_ptr()];
                    let item = StrongPtr::new(msg_send![class!(NSPasteboardItem), new]);
                    if data.is_null() || kind.is_null() || (*item).is_null() {
                        return false;
                    }
                    let ok: BOOL = msg_send![*item, setData:data forType:kind];
                    if ok != YES {
                        return false;
                    }
                    msg_send![class!(NSArray), arrayWithObject:*item]
                }
                Self::File if !url.is_null() => msg_send![class!(NSArray), arrayWithObject:url],
                Self::File => return false,
            };
            if items.is_null() || photo.is_some_and(|p| p.verify(token).is_err()) {
                return false;
            }
            let generation: isize = msg_send![board, changeCount];
            if u64::try_from(generation).ok() != Some(expected) || token.is_cancelled() {
                return false;
            }
            let _: isize = msg_send![board, clearContents];
            let ok: BOOL = msg_send![board, writeObjects:items];
            ok == YES
        };
        match photo {
            Some(photo) => with_local_url(photo.path(), write),
            None => autoreleasepool(|| write(ptr::null_mut())),
        }
    }
}
