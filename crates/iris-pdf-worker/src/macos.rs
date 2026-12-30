//! macOS PDFKit + CoreGraphics offline renderer with strict resource limits
//! and pre-READY sandbox self-verification. Never touches user files or network.
use crate::protocol::{
    FAILED, Frame, MAX_CHUNK, MAX_INPUT_BYTES, MAX_PAGES, PAGE_NUMBER, PASSWORD, SIZE,
    scaled_dimensions,
};
use std::{
    ffi::{c_char, c_void},
    fs::File,
    io,
    ptr::null_mut,
};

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
        // SAFETY: only successfully created objects are wrapped; paired release
        // runs before backing buffers drop.
        unsafe { (self.1)(self.0) }
    }
}

fn owned(object: Object, release: unsafe extern "C" fn(Object)) -> Result<Owned, u8> {
    if object.is_null() {
        return Err(FAILED);
    }
    Ok(Owned(object, release))
}

pub struct Backend;

impl Backend {
    pub fn init_and_seal() -> Result<Self, u8> {
        #[repr(C)]
        struct Limits {
            soft: u64,
            hard: u64,
        }
        unsafe extern "C" {
            fn getrlimit(resource: i32, limits: *mut Limits) -> i32;
            fn setrlimit(resource: i32, limits: *const Limits) -> i32;
        }
        // Darwin RLIMIT_CPU=0, FSIZE=1, CORE=4, NOFILE=8.
        for (resource, value) in [(0, 6), (1, 0), (4, 0), (8, 64)] {
            let mut limits = Limits { soft: 0, hard: 0 };
            // SAFETY: getrlimit initializes both rlim_t fields on success.
            if unsafe { getrlimit(resource, &mut limits) } != 0 {
                return Err(30 + resource as u8);
            }
            limits.soft = limits.soft.min(value);
            limits.hard = limits.hard.min(value);
            // SAFETY: setrlimit copies the struct before returning.
            if unsafe { setrlimit(resource, &limits) } != 0 {
                return Err(20 + resource as u8);
            }
        }
        // Verify the host sandbox-exec deny-default policy BEFORE emitting READY
        // or reading any untrusted PDF bytes.
        fn denied<T>(result: io::Result<T>) -> bool {
            result.is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
        }
        if !denied(File::open("/etc/hosts")) {
            return Err(10);
        }
        if !denied(File::create_new("denied")) {
            return Err(11);
        }
        if !denied(std::net::TcpListener::bind(("127.0.0.1", 0))) {
            return Err(12);
        }
        Ok(Self)
    }

    pub fn render(&self, pdf: &[u8], number: u32) -> Result<Frame, u8> {
        if number == 0
            || u64::try_from(pdf.len()).is_err_and(|_| true)
            || (pdf.len() as u64) > MAX_INPUT_BYTES
        {
            return Err(SIZE);
        }
        // SAFETY: CFDataCreate copies bounded input; autorelease pool, document,
        // and PDFPage outlive all borrowed CG references.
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
                message!(raw, c"initWithData:", Object, Object => data.0),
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
            let page = message!(
                document.0,
                c"pageAtIndex:",
                Object,
                usize => (number - 1) as usize
            );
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
}

// SAFETY: page is a live PDFPage inside the caller's autorelease pool.
unsafe fn text_layer(page: Object) -> Vec<u8> {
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
            0x0800_0100,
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

// SAFETY: a valid borrowed CGPDFPageRef must outlive this call.
unsafe fn raster(page: Object) -> Result<(u32, u32, Vec<u8>), u8> {
    const CROP: i32 = 1;
    const BGRA: u32 = (2 << 12) | 2;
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
        let (width, height) = scaled_dimensions(w, h).ok_or(FAILED)?;
        let target = Rect {
            x: 0.,
            y: 0.,
            width: w,
            height: h,
        };
        let scale = (f64::from(width) / w).min(f64::from(height) / h);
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
        let mut bgra = vec![255; width as usize * height as usize * 4];
        let space = owned(CGColorSpaceCreateDeviceRGB(), CGColorSpaceRelease)?;
        let context = owned(
            CGBitmapContextCreate(
                bgra.as_mut_ptr(),
                width as usize,
                height as usize,
                8,
                width as usize * 4,
                space.0,
                BGRA,
            ),
            CGContextRelease,
        )?;
        CGContextScaleCTM(context.0, scale, scale);
        CGContextConcatCTM(context.0, transform);
        CGContextDrawPDFPage(context.0, page);
        drop(context);
        Ok((width, height, bgra))
    }
}
