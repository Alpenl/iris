//! macOS system frameworks, in the sandboxed probe only. The input is NSData.
//! Never attach a PDFView, follow a link, or activate a document action.
use super::{
    FAILED,
    record::{MAX_CHUNK, MAX_EDGE, MAX_PAGES, PAGE_NUMBER, PASSWORD, SIZE},
};
use std::ffi::{c_char, c_void};
use std::ptr::null_mut;

type Object = *mut c_void;

#[repr(C)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}
#[repr(C)]
struct Transform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}
#[repr(C)]
struct Range {
    start: isize,
    length: isize,
}

#[link(name = "PDFKit", kind = "framework")]
unsafe extern "C" {
    #[link_name = "OBJC_CLASS_$_PDFDocument"]
    static PDF_DOCUMENT: u8;
}
#[link(name = "objc")]
unsafe extern "C" {
    fn sel_registerName(name: *const c_char) -> Object;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Object;
    fn objc_autoreleasePoolPop(pool: Object);
    fn objc_release(object: Object);
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataCreate(allocator: Object, bytes: *const u8, len: isize) -> Object;
    fn CFRelease(value: Object);
    fn CFStringGetLength(string: Object) -> isize;
    fn CFStringGetBytes(
        string: Object,
        range: Range,
        encoding: u32,
        loss: u8,
        external: u8,
        out: *mut u8,
        capacity: isize,
        used: *mut isize,
    ) -> isize;
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPDFDocumentIsEncrypted(document: Object) -> bool;
    fn CGPDFDocumentAllowsCopying(document: Object) -> bool;
    fn CGPDFDocumentGetNumberOfPages(document: Object) -> usize;
    fn CGPDFPageGetBoxRect(page: Object, kind: i32) -> Rect;
    fn CGPDFPageGetRotationAngle(page: Object) -> i32;
    fn CGPDFPageGetDrawingTransform(
        page: Object,
        kind: i32,
        destination: Rect,
        rotation: i32,
        preserve: bool,
    ) -> Transform;
    fn CGColorSpaceCreateDeviceRGB() -> Object;
    fn CGColorSpaceRelease(space: Object);
    fn CGBitmapContextCreate(
        bytes: *mut u8,
        width: usize,
        height: usize,
        bits: usize,
        stride: usize,
        space: Object,
        info: u32,
    ) -> Object;
    fn CGContextConcatCTM(context: Object, transform: Transform);
    fn CGContextScaleCTM(context: Object, x: f64, y: f64);
    fn CGContextDrawPDFPage(context: Object, page: Object);
    fn CGContextRelease(context: Object);
}

// All selectors are SDK constants. Each call uses its exact Objective-C ABI,
// with only object pointers or NSUInteger as arguments and return values.
macro_rules! message {
    ($target:expr, $name:literal, $result:ty $(, $kind:ty => $value:expr)?) => {{
        let send: unsafe extern "C" fn(Object, Object $(, $kind)?) -> $result =
            std::mem::transmute(objc_msgSend as *const ());
        send($target, sel_registerName($name.as_ptr()) $(, $value)?)
    }};
}

struct Owned(Object, unsafe extern "C" fn(Object));
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: only successfully created objects have an owner. The paired
        // platform release always runs before the backing byte storage drops.
        unsafe { (self.1)(self.0) }
    }
}

fn owned(object: Object, release: unsafe extern "C" fn(Object)) -> Result<Owned, u8> {
    if object.is_null() {
        return Err(FAILED);
    }
    Ok(Owned(object, release))
}

pub struct Frame {
    pub count: u32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub text: Vec<u8>,
}

// SAFETY: page is a live PDFPage in the caller's autorelease pool.
unsafe fn text_layer(page: Object) -> Vec<u8> {
    // SAFETY: The PDFPage returns an NSString, toll-free bridged to CFString.
    // Both platform lengths are checked before allocating an output buffer.
    unsafe {
        let count = message!(page, c"numberOfCharacters", usize);
        if !(1..=MAX_CHUNK).contains(&count) {
            return Vec::new();
        }
        let text = message!(page, c"string", Object);
        if text.is_null() {
            return Vec::new();
        }
        let length = CFStringGetLength(text);
        if !(1..=MAX_CHUNK as isize).contains(&length) {
            return Vec::new();
        }
        let mut out = vec![0; MAX_CHUNK.min(3 * length as usize)];
        let mut used = 0;
        let converted = CFStringGetBytes(
            text,
            Range { start: 0, length },
            0x08000100,
            0,
            0,
            out.as_mut_ptr(),
            out.len() as isize,
            &mut used,
        );
        if converted != length || !(1..=out.len() as isize).contains(&used) {
            return Vec::new();
        }
        out.truncate(used as usize);
        out
    }
}

pub fn render(pdf: &[u8], number: u32) -> Result<Frame, u8> {
    if number == 0 || u64::try_from(pdf.len()).map_or(true, |n| n > super::record::MAX_INPUT_BYTES)
    {
        return Err(SIZE);
    }
    // SAFETY: CFDataCreate copies exactly the bounded input. The autorelease
    // pool, document and selected PDFPage outlive every borrowed CG reference.
    unsafe {
        let _pool = owned(objc_autoreleasePoolPush(), objc_autoreleasePoolPop)?;
        let data = owned(
            CFDataCreate(null_mut(), pdf.as_ptr(), pdf.len() as isize),
            CFRelease,
        )?;
        let class = (&raw const PDF_DOCUMENT).cast_mut().cast();
        let raw = message!(class, c"alloc", Object);
        if raw.is_null() {
            return Err(FAILED);
        }
        let document = owned(
            message!(raw,c"initWithData:",Object, Object => data.0),
            objc_release,
        )?;
        let reference = message!(document.0, c"documentRef", Object);
        if reference.is_null() {
            return Err(FAILED);
        }
        if CGPDFDocumentIsEncrypted(reference) {
            return Err(PASSWORD);
        }
        let count = CGPDFDocumentGetNumberOfPages(reference);
        if !(1..=MAX_PAGES as usize).contains(&count) {
            return Err(SIZE);
        }
        if number as usize > count {
            return Err(PAGE_NUMBER);
        }
        let page = message!(document.0,c"pageAtIndex:",Object,usize => (number-1) as usize);
        if page.is_null() {
            return Err(FAILED);
        }
        let page_ref = message!(page, c"pageRef", Object);
        if page_ref.is_null() {
            return Err(FAILED);
        }
        let (width, height, bgra) = raster(page_ref)?;
        let text = if CGPDFDocumentAllowsCopying(reference) {
            text_layer(page)
        } else {
            Vec::new()
        };
        Ok(Frame {
            count: count as u32,
            width,
            height,
            bgra,
            text,
        })
    }
}

// SAFETY: a valid borrowed CGPDFPageRef must outlive this call.
unsafe fn raster(page: Object) -> Result<(u32, u32, Vec<u8>), u8> {
    const CROP: i32 = 1;
    const BGRA: u32 = (2 << 12) | 2; // 32-bit little endian, premultiplied first.
    // SAFETY: CoreGraphics only borrows the buffer until the context is
    // released. The format and stride below describe the whole allocation.
    unsafe {
        let rect = CGPDFPageGetBoxRect(page, CROP);
        if ![rect.x, rect.y, rect.width, rect.height]
            .iter()
            .all(|v| v.is_finite() && v.abs() <= 1e7)
            || rect.width <= 0.0
            || rect.height <= 0.0
        {
            return Err(FAILED);
        }
        let (w, h) = match CGPDFPageGetRotationAngle(page).rem_euclid(360) {
            90 | 270 => (rect.height, rect.width),
            0 | 180 => (rect.width, rect.height),
            _ => return Err(FAILED),
        };
        let edge = |v: f64| (v / w.max(h) * f64::from(MAX_EDGE)).round().max(1.0) as usize;
        let (width, height) = (edge(w), edge(h));
        // CoreGraphics centers pages smaller than the destination at 1:1.
        // Compute crop and rotation in points, then map points to pixels.
        let target = Rect {
            x: 0.,
            y: 0.,
            width: w,
            height: h,
        };
        let scale = (width as f64 / w).min(height as f64 / h);
        if !scale.is_finite() || scale <= 0.0 {
            return Err(FAILED);
        }
        let transform = CGPDFPageGetDrawingTransform(page, CROP, target, 0, true);
        if ![
            transform.a,
            transform.b,
            transform.c,
            transform.d,
            transform.tx,
            transform.ty,
        ]
        .iter()
        .all(|v| v.is_finite())
        {
            return Err(FAILED);
        }
        let mut bgra = vec![255; width * height * 4];
        let space = owned(CGColorSpaceCreateDeviceRGB(), CGColorSpaceRelease)?;
        let context = owned(
            CGBitmapContextCreate(
                bgra.as_mut_ptr(),
                width,
                height,
                8,
                width * 4,
                space.0,
                BGRA,
            ),
            CGContextRelease,
        )?;
        CGContextScaleCTM(context.0, scale, scale);
        CGContextConcatCTM(context.0, transform);
        CGContextDrawPDFPage(context.0, page);
        drop(context);
        Ok((width as u32, height as u32, bgra))
    }
}
