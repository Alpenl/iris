//! Fast macOS ImageIO thumbnail decoder (supports HEIC/AVIF/JPEG/PNG/WebP/TIFF)
//! and own-window debug PNG snapshot helper.

use std::ffi::c_void;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use gpui::RenderImage;

use super::{
    CFDictionaryCreate, CFNumberCreate, CFRelease, CFURLCreateFromFileSystemRepresentation,
    kCFBooleanTrue, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
};
use crate::platform::valid_thumbnail_source;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFGetTypeID(value: *const c_void) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(value: *const c_void, ty: isize, out: *mut c_void) -> u8;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: *const c_void;
    fn CGImageGetBytesPerRow(image: *mut c_void) -> usize;
    fn CGImageGetWidth(image: *mut c_void) -> usize;
    fn CGImageGetHeight(image: *mut c_void) -> usize;
    fn CGImageGetAlphaInfo(image: *mut c_void) -> u32;
    fn CGImageRelease(image: *mut c_void);
    fn CGColorSpaceCreateWithName(name: *const c_void) -> *mut c_void;
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGBitmapContextGetData(ctx: *mut c_void) -> *mut c_void;
    fn CGBitmapContextCreateImage(ctx: *mut c_void) -> *mut c_void;
    fn CGContextDrawImage(ctx: *mut c_void, rect: CGRect, image: *mut c_void);
    fn CGContextRelease(ctx: *mut c_void);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn CGWindowListCreateImage(
        rect: CGRect,
        option: u32,
        window_id: u32,
        image_option: u32,
    ) -> *mut c_void;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageSourceCreateWithURL(url: *const c_void, options: *const c_void) -> *mut c_void;
    fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *mut c_void;
    fn CGImageSourceGetCount(src: *mut c_void) -> usize;
    fn CGImageSourceGetStatusAtIndex(src: *mut c_void, index: usize) -> i32;
    fn CGImageSourceCopyPropertiesAtIndex(
        src: *mut c_void,
        index: usize,
        options: *const c_void,
    ) -> *const c_void;
    fn CGImageSourceCreateThumbnailAtIndex(
        isrc: *mut c_void,
        index: usize,
        options: *const c_void,
    ) -> *mut c_void;
    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn CGImageDestinationCreateWithURL(
        url: *const c_void,
        ty: *const c_void,
        count: usize,
        opts: *const c_void,
    ) -> *mut c_void;
    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn CGImageDestinationAddImage(dest: *mut c_void, image: *mut c_void, props: *const c_void);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn CGImageDestinationFinalize(dest: *mut c_void) -> bool;
    static kCGImageSourceShouldCacheImmediately: *const c_void;
    static kCGImageSourceCreateThumbnailFromImageAlways: *const c_void;
    static kCGImagePropertyOrientation: *const c_void;
    static kCGImagePropertyPixelWidth: *const c_void;
    static kCGImagePropertyPixelHeight: *const c_void;
    static kCGImageSourceCreateThumbnailFromImageIfAbsent: *const c_void;
    static kCGImageSourceCreateThumbnailWithTransform: *const c_void;
    static kCGImageSourceThumbnailMaxPixelSize: *const c_void;
}

fn oriented_dimensions(src: *mut c_void) -> Option<(u32, u32)> {
    // SAFETY: `src` is a live non-null `CGImageSourceRef` owned by the caller; `props` is
    // checked non-null and released via `CFRelease` on every exit path.
    unsafe {
        let props = CGImageSourceCopyPropertiesAtIndex(src, 0, ptr::null());
        if props.is_null() {
            return None;
        }
        let dimension = |key| -> u64 {
            let value = CFDictionaryGetValue(props, key);
            let mut n = 0i64;
            // kCFNumberSInt64Type = 4.
            if value.is_null()
                || CFGetTypeID(value) != CFNumberGetTypeID()
                || CFNumberGetValue(value, 4, (&mut n as *mut i64).cast()) == 0
            {
                return 0;
            }
            n as u64
        };
        let w = dimension(kCGImagePropertyPixelWidth);
        let h = dimension(kCGImagePropertyPixelHeight);
        let orientation = dimension(kCGImagePropertyOrientation);
        CFRelease(props);
        if !valid_thumbnail_source(w, h) {
            return None;
        }
        Some(if matches!(orientation, 5..=8) {
            (h as u32, w as u32)
        } else {
            (w as u32, h as u32)
        })
    }
}

/// A retained, immutable CGImage. No GPUI conversion or loss of its color space.
pub(crate) struct PhotoPixels {
    pub(crate) source: (u32, u32),
    pub(crate) size: (u32, u32),
    pub(crate) bytes: u64,
    image: *mut c_void,
}

// SAFETY: ImageIO creates a non-mutable CGImage. No source or drawing context
// escapes the worker. Consumers only retain it as CALayer contents.
unsafe impl Send for PhotoPixels {}
unsafe impl Sync for PhotoPixels {}

impl PhotoPixels {
    pub(crate) fn cg_image(&self) -> *mut c_void {
        self.image
    }
}

impl Drop for PhotoPixels {
    fn drop(&mut self) {
        // SAFETY: `PhotoPixels` owns a retained `CGImageRef` released exactly once on drop.
        unsafe { CGImageRelease(self.image) };
    }
}

/// Snapshot an owned sRGB bitmap. CoreGraphics owns the storage, so an
/// immutable image can safely outlive both the input slice and the context.
pub(crate) fn photo_from_bgra(size: (u32, u32), data: &[u8]) -> Option<PhotoPixels> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    if w == 0 || h == 0 || w.checked_mul(h)?.checked_mul(4)? != data.len() {
        return None;
    }
    // SAFETY: The bitmap uses an explicit 4*w stride, BGRA8 premultiplied.
    // Copy exactly the verified number of bytes into the context's own storage.
    unsafe {
        let cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if cs.is_null() {
            return None;
        }
        let ctx = CGBitmapContextCreate(ptr::null_mut(), w, h, 8, w * 4, cs, (2 << 12) | 2);
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            return None;
        }
        let dst = CGBitmapContextGetData(ctx).cast::<u8>();
        if dst.is_null() {
            CGContextRelease(ctx);
            return None;
        }
        ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
        let image = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        if image.is_null() {
            return None;
        }
        Some(PhotoPixels {
            source: size,
            size,
            bytes: CGImageGetBytesPerRow(image).saturating_mul(h) as u64,
            image,
        })
    }
}

pub(crate) fn decode_photo(path: &Path, max_edge: u32) -> Option<PhotoPixels> {
    if !(1..=8192).contains(&max_edge) {
        return None;
    }
    objc::rc::autoreleasepool(|| imageio_pixels(path, max_edge, true))
}

pub(crate) fn decode_photo_bytes(bytes: &[u8], max_edge: u32) -> Option<PhotoPixels> {
    if bytes.is_empty() || !(1..=8192).contains(&max_edge) {
        return None;
    }
    objc::rc::autoreleasepool(|| imageio_pixels_bytes(bytes, max_edge, true))
}

fn imageio_pixels_bytes(bytes: &[u8], max_dim: u32, viewport: bool) -> Option<PhotoPixels> {
    use cocoa::base::{NO, id};
    use objc::{class, msg_send, sel, sel_impl};
    // SAFETY: `bytes` outlives the `NSData` no-copy wrapper (`freeWhenDone: NO`) and the
    // ImageIO source consumed by `pixels_from_source` within this synchronous call.
    unsafe {
        let data: id = msg_send![
            class!(NSData),
            dataWithBytesNoCopy: bytes.as_ptr().cast::<c_void>()
            length: bytes.len()
            freeWhenDone: NO
        ];
        if data.is_null() {
            return None;
        }
        let src = CGImageSourceCreateWithData(data.cast(), ptr::null());
        pixels_from_source(src, max_dim, viewport)
    }
}

// Filmstrip decoding can use an embedded thumbnail. A viewport must always
// sample the original, otherwise an embedded JPEG can silently limit zoom.
fn imageio_pixels(path: &Path, max_dim: u32, viewport: bool) -> Option<PhotoPixels> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: `bytes` stays alive for `CFURLCreateFromFileSystemRepresentation`; `url` is
    // released immediately after creating `src`, and `pixels_from_source` takes ownership of `src`.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            false,
        );
        if url.is_null() {
            return None;
        }
        let src = CGImageSourceCreateWithURL(url, ptr::null());
        CFRelease(url);
        pixels_from_source(src, max_dim, viewport)
    }
}

/// Consume one retained ImageIO source. The pointer may be null on failure.
unsafe fn pixels_from_source(
    src: *mut c_void,
    max_dim: u32,
    viewport: bool,
) -> Option<PhotoPixels> {
    // SAFETY: Caller transfers one retained `CGImageSourceRef` (or null); every created
    // CoreFoundation object (`num`, `opts`, `src`, and rejected `cg_img`) is released before return.
    unsafe {
        if src.is_null() {
            return None;
        }
        let Some(source) = oriented_dimensions(src) else {
            CFRelease(src);
            return None;
        };
        if viewport && CGImageSourceGetCount(src) != 1 {
            CFRelease(src);
            return None;
        }
        let max_i32 = max_dim as i32;
        // kCFNumberSInt32Type = 3.
        let num = CFNumberCreate(ptr::null(), 3, &max_i32 as *const i32 as *const c_void);
        if num.is_null() {
            CFRelease(src);
            return None;
        }
        let keys = [
            if viewport {
                kCGImageSourceCreateThumbnailFromImageAlways
            } else {
                kCGImageSourceCreateThumbnailFromImageIfAbsent
            },
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,
            kCGImageSourceShouldCacheImmediately,
        ];
        let vals = [kCFBooleanTrue, kCFBooleanTrue, num, kCFBooleanTrue];
        let opts = CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );
        if opts.is_null() {
            CFRelease(num);
            CFRelease(src);
            return None;
        }
        let cg_img = CGImageSourceCreateThumbnailAtIndex(src, 0, opts);
        CFRelease(opts);
        CFRelease(num);
        let complete = !viewport || CGImageSourceGetStatusAtIndex(src, 0) == 0;
        CFRelease(src);
        if cg_img.is_null() {
            return None;
        }
        let w = CGImageGetWidth(cg_img);
        let h = CGImageGetHeight(cg_img);
        let bytes = CGImageGetBytesPerRow(cg_img).saturating_mul(h);
        let limit = if viewport { max_dim as usize } else { 2048 };
        if !complete
            || w == 0
            || h == 0
            || w.max(h) > limit
            || bytes == 0
            || bytes > 200 * 1024 * 1024
        {
            CGImageRelease(cg_img);
            return None;
        }
        Some(PhotoPixels {
            source,
            size: (w as u32, h as u32),
            bytes: bytes as u64,
            image: cg_img,
        })
    }
}

pub(in crate::platform) fn decode_thumbnail_imageio(
    path: &Path,
    max_dim: u32,
) -> Option<Arc<RenderImage>> {
    let image = imageio_pixels(path, max_dim, false)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(
        straight_bgra(&image)?,
    )])))
}

pub(in crate::platform) fn decode_thumbnail_imageio_bytes(
    bytes: &[u8],
    max_dim: u32,
) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() {
        return None;
    }
    let image = objc::rc::autoreleasepool(|| imageio_pixels_bytes(bytes, max_dim, false))?;
    Some(Arc::new(RenderImage::new([image::Frame::new(
        straight_bgra(&image)?,
    )])))
}

/// Decode a verified file handle, never a second lookup of a mutable source
/// path. ImageIO handles HEIF colour and container transforms here as in the
/// viewport. Keep the borrowed bytes alive until every native object is gone.
pub(super) fn transfer_bgra(bytes: &[u8]) -> Option<image::RgbaImage> {
    use cocoa::base::{NO, id};
    use objc::{class, msg_send, sel, sel_impl};
    // SAFETY: `bytes` outlives the autorelease pool and the `NSData` no-copy wrapper (`freeWhenDone: NO`);
    // `src` is released on early exit or consumed by `pixels_from_source`.
    objc::rc::autoreleasepool(|| unsafe {
        let data: id = msg_send![class!(NSData), dataWithBytesNoCopy: bytes.as_ptr().cast::<c_void>() length: bytes.len() freeWhenDone: NO];
        if data.is_null() {
            return None;
        }
        let src = CGImageSourceCreateWithData(data.cast(), ptr::null());
        if src.is_null() {
            return None;
        }
        let Some((w, h)) = oriented_dimensions(src)
            .filter(|(w, h)| u64::from(*w) * u64::from(*h) * 4 <= 200 << 20)
        else {
            CFRelease(src);
            return None;
        };
        let image = pixels_from_source(src, w.max(h), true)?;
        if image.size != image.source {
            return None;
        }
        straight_bgra(&image)
    })
}

pub(super) fn straight_bgra(image: &PhotoPixels) -> Option<image::RgbaImage> {
    let cg_img = image.cg_image();
    let (w, h) = (image.size.0 as usize, image.size.1 as usize);
    // SAFETY: `cg_img` is a retained `CGImageRef` of size `(w, h)`; `pixels` provides `w * h * 4`
    // writable bytes matching the `w * 4` stride, and both `ctx` and `cs` are released before return.
    unsafe {
        // kCGImageAlphaNone (0), kCGImageAlphaNoneSkipLast (5), kCGImageAlphaNoneSkipFirst (6)
        // are guaranteed opaque; skip the post-draw unpremultiply pass for JPEG/HEIC/opaque photos.
        let alpha_info = CGImageGetAlphaInfo(cg_img);
        let is_opaque = matches!(alpha_info, 0 | 5 | 6);
        let mut pixels = vec![0u8; w * h * 4];
        let mut cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if cs.is_null() {
            cs = CGColorSpaceCreateDeviceRGB();
        }
        if cs.is_null() {
            return None;
        }
        // kCGBitmapByteOrder32Little (2<<12) | kCGImageAlphaPremultipliedFirst (2) => BGRA8 premul.
        let ctx = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            cs,
            (2 << 12) | 2,
        );
        let drawn = !ctx.is_null();
        if drawn {
            CGContextDrawImage(
                ctx,
                CGRect {
                    x: 0.,
                    y: 0.,
                    w: w as f64,
                    h: h as f64,
                },
                cg_img,
            );
            CGContextRelease(ctx);
        }
        CGColorSpaceRelease(cs);
        if !drawn {
            return None;
        }
        // GPUI RenderImage expects straight (unpremultiplied) BGRA.
        if !is_opaque {
            for px in pixels.as_chunks_mut::<4>().0 {
                let a = px[3];
                if a > 0 && a < 255 {
                    let alpha = u32::from(a);
                    let half = alpha / 2;
                    px[0] = ((u32::from(px[0]) * 255 + half) / alpha).min(255) as u8;
                    px[1] = ((u32::from(px[1]) * 255 + half) / alpha).min(255) as u8;
                    px[2] = ((u32::from(px[2]) * 255 + half) / alpha).min(255) as u8;
                }
            }
        }
        image::RgbaImage::from_raw(w as u32, h as u32, pixels)
    }
}

/// Older systems lack ScreenCaptureKit's current-process-only window list.
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(super) fn legacy_snapshot(number: u32, path: &Path) -> anyhow::Result<()> {
    // SAFETY: The caller obtained the window number from its live AppKit view.
    unsafe {
        let null_rect = CGRect {
            x: f64::INFINITY,
            y: f64::INFINITY,
            w: 0.,
            h: 0.,
        };
        let image = CGWindowListCreateImage(null_rect, 1 << 3, number, (1 << 0) | (1 << 3));
        if image.is_null() {
            anyhow::bail!("CGWindowListCreateImage returned null");
        }
        let result = write_snapshot(image, path);
        CGImageRelease(image);
        result
    }
}

/// The caller keeps the CGImage alive until the PNG has been finalized.
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(super) unsafe fn write_snapshot(image: *mut c_void, path: &Path) -> anyhow::Result<()> {
    // SAFETY: Caller guarantees `image` is a valid `CGImageRef` for the duration of this call;
    // all created CF objects (`url`, `ty`, `dest`) are checked and released before return.
    unsafe {
        let bytes = path.as_os_str().as_bytes();
        let url = CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            false,
        );
        let ty = super::CFStringCreateWithCString(ptr::null(), c"public.png".as_ptr(), 0x0800_0100);
        if url.is_null() || ty.is_null() {
            if !url.is_null() {
                CFRelease(url);
            }
            if !ty.is_null() {
                CFRelease(ty);
            }
            anyhow::bail!("creating PNG destination failed");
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
        if !ok {
            anyhow::bail!("writing PNG failed");
        }
    }
    Ok(())
}
