//! Explicit synthetic video probe only. Never request a display or a global window list.
#![cfg(all(target_os = "macos", feature = "devtools"))]

use std::ffi::{c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{OnceLock, mpsc};

use block2::RcBlock;
use objc::rc::StrongPtr;
use objc::runtime::{BOOL, Class, NO, Object, YES};
use objc::{class, msg_send, sel, sel_impl};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

type Id = *mut Object;
pub(crate) type Colors = [[u8; 3]; 3];
type Sample = Result<Colors, &'static str>;

fn window_number(window: &gpui::Window) -> Result<u32, &'static str> {
    // SAFETY: The borrowed AppKit handle keeps its NSView alive on the main thread.
    // Only the positive window number escapes this function.
    unsafe {
        let main: BOOL = msg_send![class!(NSThread), isMainThread];
        if main == NO || !supported() {
            return Err("current-process window sampling unavailable");
        }
        let handle = HasWindowHandle::window_handle(window).map_err(|_| "missing window handle")?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err("expected an AppKit window");
        };
        let view = appkit.ns_view.as_ptr().cast::<Object>();
        let win: Id = msg_send![view, window];
        if win.is_null() {
            return Err("detached GPUI view");
        }
        let visible: usize = msg_send![win, occlusionState];
        let minimized: BOOL = msg_send![win, isMiniaturized];
        if minimized == YES || visible & (1 << 1) == 0 {
            return Err("probe window not visible");
        }
        let number: isize = msg_send![win, windowNumber];
        let Ok(number @ 1..) = u32::try_from(number) else {
            return Err("missing window number");
        };
        Ok(number)
    }
}

/// Call on the main thread and poll the receiver with a deadline on subsequent frames.
pub(crate) fn sample(window: &gpui::Window) -> Result<mpsc::Receiver<Sample>, &'static str> {
    let number = window_number(window)?;
    let (tx, rx) = mpsc::sync_channel(1);
    let ready = RcBlock::new(move |content: *mut c_void, error: *mut c_void| {
        let result = guarded(|| {
            if content.is_null() || !error.is_null() {
                return Err("own-window lookup failed");
            }
            // SAFETY: SCK lends this process's content for this callback only.
            unsafe { request(content.cast(), number, tx.clone()) }
        });
        if let Err(error) = result {
            let _ = tx.try_send(Err(error));
        }
    });
    // SAFETY: The selector was checked below. SCK retains the copied completion block.
    unsafe {
        let _: () = msg_send![class!(SCShareableContent),
            getCurrentProcessShareableContentWithCompletionHandler: std::ptr::from_ref(&*ready).cast::<c_void>()];
    }
    Ok(rx)
}

/// Capture this process's live GPUI window as a full-resolution Retina PNG without
/// requesting Screen Recording permission (macOS 14.4+ current-process ScreenCaptureKit).
pub(crate) fn capture_png(
    window: &gpui::Window,
    path: &Path,
) -> Result<mpsc::Receiver<Result<(), &'static str>>, &'static str> {
    let number = window_number(window)?;
    let path = path.to_path_buf();
    let (tx, rx) = mpsc::sync_channel(1);
    let ready = RcBlock::new(move |content: *mut c_void, error: *mut c_void| {
        let result = guarded(|| {
            if content.is_null() || !error.is_null() {
                return Err("own-window lookup failed");
            }
            // SAFETY: SCK lends this process's content for this callback only.
            unsafe { request_png(content.cast(), number, path.clone(), tx.clone()) }
        });
        if let Err(error) = result {
            let _ = tx.try_send(Err(error));
        }
    });
    // SAFETY: The selector was checked by `supported()`. SCK retains the copied completion block.
    unsafe {
        let _: () = msg_send![class!(SCShareableContent),
            getCurrentProcessShareableContentWithCompletionHandler: std::ptr::from_ref(&*ready).cast::<c_void>()];
    }
    Ok(rx)
}

fn supported() -> bool {
    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    }
    const RTLD_LAZY: i32 = 1;
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    // SAFETY: Keep the framework loaded for both callbacks. Only macOS 14.4+
    // provides the current-process query. No fallback may widen its scope.
    *AVAILABLE.get_or_init(|| unsafe {
        let path = c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit";
        if dlopen(path.as_ptr(), RTLD_LAZY).is_null() {
            return false;
        }
        let Some(content) = Class::get("SCShareableContent") else { return false };
        let enabled: BOOL = msg_send![content, respondsToSelector: sel!(getCurrentProcessShareableContentWithCompletionHandler:)];
        enabled == YES && Class::get("SCScreenshotManager").is_some()
    })
}

fn guarded<T>(f: impl FnOnce() -> Result<T, &'static str>) -> Result<T, &'static str> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        std::mem::forget(panic); // A panic payload must not unwind into Cocoa on drop.
        Err("window sample callback failed")
    })
}

unsafe fn find_own_window(content: Id, number: u32) -> Result<Id, &'static str> {
    // SAFETY: Only borrow SCWindow objects from this live current-process list.
    // Verify both identifiers before creating any filter.
    unsafe {
        let windows: Id = msg_send![content, windows];
        if windows.is_null() {
            return Err("no probe windows");
        }
        let count: usize = msg_send![windows, count];
        (0..count)
            .find_map(|i| {
                let item: Id = msg_send![windows, objectAtIndex: i];
                if item.is_null() {
                    return None;
                }
                let id: u32 = msg_send![item, windowID];
                if id != number {
                    return None;
                }
                let owner: Id = msg_send![item, owningApplication];
                if owner.is_null() {
                    return None;
                }
                let pid: i32 = msg_send![owner, processID];
                (pid > 0 && pid as u32 == std::process::id()).then_some(item)
            })
            .ok_or("probe window unavailable")
    }
}

unsafe fn request(
    content: Id,
    number: u32,
    tx: mpsc::SyncSender<Sample>,
) -> Result<(), &'static str> {
    // SAFETY: Caller passes a live current-process SCShareableContent.
    let item = unsafe { find_own_window(content, number)? };

    let finished = RcBlock::new(move |image: *mut c_void, error: *mut c_void| {
        let result = guarded(|| {
            if image.is_null() || !error.is_null() {
                return Err("window sample unavailable");
            }
            // SAFETY: The CGImage is borrowed only during this completion.
            // Quartz bitmap coordinates start at the bottom. Return the center,
            // then two separate markers in visual top-to-bottom order.
            unsafe { Ok([tile(image, 2)?, tile(image, 3)?, tile(image, 1)?]) }
        });
        let _ = tx.try_send(result);
    });
    // SAFETY: The framework retains the filter, configuration and copied block.
    // This single-window filter excludes the desktop and every other application.
    unsafe {
        let filter: Id = msg_send![class!(SCContentFilter), alloc];
        if filter.is_null() {
            return Err("missing window filter");
        }
        let filter: Id = msg_send![filter, initWithDesktopIndependentWindow: item];
        if filter.is_null() {
            return Err("window filter unavailable");
        }
        let filter = StrongPtr::new(filter);
        let config: Id = msg_send![class!(SCStreamConfiguration), new];
        if config.is_null() {
            return Err("missing window configuration");
        }
        let config = StrongPtr::new(config);
        let bounds: Rect = msg_send![*filter, contentRect];
        let scale = (320.0 / bounds.w.max(bounds.h)).min(1.0);
        let w = (bounds.w * scale).round() as usize;
        let h = (bounds.h * scale).round() as usize;
        if w.min(h) < SIDE || w.max(h) > 320 {
            return Err("invalid window dimensions");
        }
        let _: () = msg_send![*config, setWidth: w];
        let _: () = msg_send![*config, setHeight: h];
        let _: () = msg_send![*config, setIgnoreShadowsSingleWindow: YES];
        let _: () = msg_send![*config, setIncludeChildWindows: NO];
        let _: () = msg_send![*config, setShowsCursor: NO];
        let _: () = msg_send![class!(SCScreenshotManager),
            captureImageWithFilter: *filter configuration: *config completionHandler: std::ptr::from_ref(&*finished).cast::<c_void>()];
    }
    Ok(())
}

unsafe fn request_png(
    content: Id,
    number: u32,
    path: PathBuf,
    tx: mpsc::SyncSender<Result<(), &'static str>>,
) -> Result<(), &'static str> {
    // SAFETY: Caller passes a live current-process SCShareableContent.
    let item = unsafe { find_own_window(content, number)? };

    let finished = RcBlock::new(move |image: *mut c_void, error: *mut c_void| {
        let result = guarded(|| {
            if image.is_null() || !error.is_null() {
                return Err("window screenshot unavailable");
            }
            // SAFETY: ImageIO borrows the CGImage before this completion returns.
            unsafe { write_png(image, &path) }
        });
        let _ = tx.try_send(result);
    });
    // SAFETY: Single-window filter scoped strictly to this process's live window.
    unsafe {
        let filter: Id = msg_send![class!(SCContentFilter), alloc];
        if filter.is_null() {
            return Err("missing window filter");
        }
        let filter: Id = msg_send![filter, initWithDesktopIndependentWindow: item];
        if filter.is_null() {
            return Err("window filter unavailable");
        }
        let filter = StrongPtr::new(filter);
        let config: Id = msg_send![class!(SCStreamConfiguration), new];
        if config.is_null() {
            return Err("missing window configuration");
        }
        let config = StrongPtr::new(config);
        let bounds: Rect = msg_send![*filter, contentRect];
        let scale: f32 = msg_send![*filter, pointPixelScale];
        let factor = if scale.is_finite() && scale > 0.0 {
            f64::from(scale)
        } else {
            1.0
        };
        let w = (bounds.w * factor).round() as usize;
        let h = (bounds.h * factor).round() as usize;
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return Err("invalid screenshot dimensions");
        }
        let _: () = msg_send![*config, setWidth: w];
        let _: () = msg_send![*config, setHeight: h];
        let _: () = msg_send![*config, setIgnoreShadowsSingleWindow: YES];
        let _: () = msg_send![*config, setIncludeChildWindows: NO];
        let _: () = msg_send![*config, setShowsCursor: NO];
        let _: () = msg_send![class!(SCScreenshotManager),
            captureImageWithFilter: *filter configuration: *config completionHandler: std::ptr::from_ref(&*finished).cast::<c_void>()];
    }
    Ok(())
}

unsafe fn write_png(image: *mut c_void, path: &Path) -> Result<(), &'static str> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: `image` is a valid borrowed CGImageRef; every created CF object
    // is checked for null and released via CFRelease before return.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            false,
        );
        let ty = CFStringCreateWithCString(ptr::null(), c"public.png".as_ptr(), 0x0800_0100);
        if url.is_null() || ty.is_null() {
            if !url.is_null() {
                CFRelease(url);
            }
            if !ty.is_null() {
                CFRelease(ty);
            }
            return Err("creating PNG destination failed");
        }
        let dest = CGImageDestinationCreateWithURL(url, ty, 1, ptr::null());
        let ok = !dest.is_null() && {
            CGImageDestinationAddImage(dest, image, ptr::null());
            CGImageDestinationFinalize(dest)
        };
        if !dest.is_null() {
            CFRelease(dest);
        }
        CFRelease(ty);
        CFRelease(url);
        if ok {
            Ok(())
        } else {
            Err("writing PNG failed")
        }
    }
}

const SIDE: usize = 8;

unsafe fn tile(image: *mut c_void, quarter: usize) -> Result<[u8; 3], &'static str> {
    const RGBA: u32 = (4 << 12) | 1; // 32-bit big-endian, premultiplied alpha last
    let mut pixels = [[0u8; 4]; SIDE * SIDE];
    // SAFETY: The bitmap has exactly SIDE rows of SIDE premultiplied RGBA pixels.
    // The context clips the translated image to one tile and is released
    // before Rust reads or drops the stack buffer.
    unsafe {
        let w = CGImageGetWidth(image);
        let h = CGImageGetHeight(image);
        if w.min(h) < 2 * SIDE || w.max(h) > 4096 || !(1..=3).contains(&quarter) {
            return Err("invalid window sample");
        }
        let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if space.is_null() {
            return Err("sRGB unavailable");
        }
        let ctx = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            SIDE,
            SIDE,
            8,
            SIDE * 4,
            space,
            RGBA,
        );
        CGColorSpaceRelease(space);
        if ctx.is_null() {
            return Err("window sample context unavailable");
        }
        let rect = Rect {
            x: -(((w - SIDE) / 2) as f64),
            y: -((h * quarter / 4 - SIDE / 2) as f64),
            w: w as f64,
            h: h as f64,
        };
        CGContextDrawImage(ctx, rect, image);
        CGContextRelease(ctx);
    }
    if pixels.iter().any(|p| p[3] != 255) {
        return Err("window tile not opaque");
    }
    Ok(std::array::from_fn(|c| {
        (pixels.iter().map(|p| p[c] as usize).sum::<usize>() / pixels.len()) as u8
    }))
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        buffer: *const u8,
        buf_len: isize,
        is_directory: bool,
    ) -> *const c_void;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithURL(
        url: *const c_void,
        ty: *const c_void,
        count: usize,
        opts: *const c_void,
    ) -> *mut c_void;
    fn CGImageDestinationAddImage(dest: *mut c_void, image: *mut c_void, props: *const c_void);
    fn CGImageDestinationFinalize(dest: *mut c_void) -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: *const c_void;
    fn CGImageGetWidth(image: *mut c_void) -> usize;
    fn CGImageGetHeight(image: *mut c_void) -> usize;
    fn CGColorSpaceCreateWithName(name: *const c_void) -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits: usize,
        stride: usize,
        space: *mut c_void,
        flags: u32,
    ) -> *mut c_void;
    fn CGContextDrawImage(ctx: *mut c_void, rect: Rect, image: *mut c_void);
    fn CGContextRelease(ctx: *mut c_void);
}
