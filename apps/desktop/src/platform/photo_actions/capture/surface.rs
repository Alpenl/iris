use super::frame::{Raster, span};
use iris_base::rt::CancelToken;
use iris_media::{SurfaceFrame, VideoLayout};
use std::{
    ffi::c_void,
    io::{self, ErrorKind},
    ptr,
};

type Handle = *mut c_void;
const READ_ONLY: u32 = 1;

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLock(surface: Handle, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: Handle, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(surface: Handle) -> *const u8;
    fn IOSurfaceGetWidth(surface: Handle) -> usize;
    fn IOSurfaceGetHeight(surface: Handle) -> usize;
    fn IOSurfaceGetBytesPerElement(surface: Handle) -> usize;
    fn IOSurfaceGetBytesPerRow(surface: Handle) -> usize;
    fn IOSurfaceGetPixelFormat(surface: Handle) -> u32;
    fn IOSurfaceGetPlaneCount(surface: Handle) -> usize;
    fn IOSurfaceGetAllocSize(surface: Handle) -> usize;
}

struct Locked<'a>(Option<&'a SurfaceFrame>);

impl Locked<'_> {
    fn unlock(&mut self) -> bool {
        let Some(frame) = self.0.take() else {
            return true;
        };
        // SAFETY: the lease still owns the exact surface whose read lock
        // succeeded. No borrowed bytes survive this call.
        unsafe { IOSurfaceUnlock(frame.as_ptr(), READ_ONLY, ptr::null_mut()) == 0 }
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        self.unlock();
    }
}

pub(super) fn read(
    frame: &SurfaceFrame,
    layout: VideoLayout,
    token: &CancelToken,
) -> io::Result<Raster> {
    let raw = frame.as_ptr();
    // SAFETY: the renderer returns a complete immutable IOSurface after
    // glFinish. Its pool excludes a slot for as long as this lease exists.
    if raw.is_null() || unsafe { IOSurfaceLock(raw, READ_ONLY, ptr::null_mut()) } != 0 {
        return Err(ErrorKind::Unsupported.into());
    }
    let mut guard = Locked(Some(frame));
    // SAFETY: require the renderer's one packed BGRA plane, a valid row
    // stride, and a checked copy span entirely inside the locked surface.
    let output = unsafe {
        if IOSurfaceGetPlaneCount(raw) != 0
            || IOSurfaceGetBytesPerElement(raw) != 4
            || IOSurfaceGetPixelFormat(raw) != u32::from_be_bytes(*b"BGRA")
        {
            return Err(ErrorKind::Unsupported.into());
        }
        let width = IOSurfaceGetWidth(raw);
        let height = IOSurfaceGetHeight(raw);
        let stride = IOSurfaceGetBytesPerRow(raw);
        let size = span(width, height, stride).ok_or(ErrorKind::Unsupported)?;
        let address = IOSurfaceGetBaseAddress(raw);
        if address.is_null() || size > IOSurfaceGetAllocSize(raw) {
            return Err(ErrorKind::Unsupported.into());
        }
        // Row padding is private to the allocator and need not be initialized.
        Raster::rows(
            width,
            height,
            layout.rotation(),
            layout.mirrors(),
            token,
            |row| std::slice::from_raw_parts(address.add(row * stride), width * 4),
        )
    };
    if !guard.unlock() {
        return Err(ErrorKind::Unsupported.into());
    }
    output
}
