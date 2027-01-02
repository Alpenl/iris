//! macOS accelerated path. The media worker owns one current CGL context.
//! Only a finished IOSurface lease crosses to the UI, never a GL object.

mod ffi;

use super::{RenderContext, RenderHandle};
use crate::{Error, Result, sys};
use ffi::*;
use std::ffi::c_char;
use std::ptr::{self, NonNull};
use std::sync::Arc;

const FRAMEBUFFER: u32 = 0x8d40;
const COMPLETE: u32 = 0x8cd5;
const COLOR0: u32 = 0x8ce0;
const RECTANGLE: u32 = 0x84f5;
const RGBA: u32 = 0x1908;
const BGRA: u32 = 0x80e1;
const UINT_8888_REV: u32 = 0x8367;
const MAX_SURFACES: usize = 4;

fn unavailable(reason: &'static str) -> Error {
    Error {
        code: sys::MPV_ERROR_INVALID_PARAMETER,
        context: reason.into(),
    }
}

struct Context(NonNull<std::ffi::c_void>);

impl Context {
    fn new() -> Result<Self> {
        let mut format = ptr::null_mut();
        let mut count = 0;
        let mut context = ptr::null_mut();
        // kCGLPFAOpenGLProfile, 3.2 Core, Accelerated, AllowOfflineRenderers.
        let attrs = [99, 0x3200, 73, 96, 0];
        // SAFETY: This worker has no other CGL owner. The format array is
        // terminated, output pointers are live, both create calls transfer +1.
        unsafe {
            if !CGLGetCurrentContext().is_null()
                || CGLChoosePixelFormat(attrs.as_ptr(), &mut format, &mut count) != 0
                || format.is_null()
            {
                return Err(unavailable("no dedicated accelerated CGL context"));
            }
            let status = CGLCreateContext(format, ptr::null_mut(), &mut context);
            CGLReleasePixelFormat(format);
            if status != 0 {
                return Err(unavailable("CGLCreateContext"));
            }
            let owned = Self(NonNull::new(context).ok_or_else(|| unavailable("null CGL context"))?);
            if CGLSetCurrentContext(context) != 0 {
                return Err(unavailable("CGLSetCurrentContext"));
            }
            Ok(owned)
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: Last field destroyed on the creating thread, after all
        // libmpv and target state. No other context was displaced.
        unsafe {
            CGLSetCurrentContext(ptr::null_mut());
            CGLReleaseContext(self.0.as_ptr());
        }
    }
}

#[derive(Debug)]
struct Cf(NonNull<std::ffi::c_void>);

impl Cf {
    fn created(value: Handle) -> Result<Self> {
        NonNull::new(value)
            .map(Self)
            .ok_or_else(|| unavailable("IOSurface allocation"))
    }

    fn ptr(&self) -> Handle {
        self.0.as_ptr()
    }

    fn number(value: i32) -> Result<Self> {
        // SAFETY: kCFNumberSInt32Type copies the signed 32-bit value.
        Self::created(unsafe { CFNumberCreate(ptr::null_mut(), 3, &value) })
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        // SAFETY: This guard owns one Create reference.
        unsafe { CFRelease(self.ptr()) };
    }
}

#[derive(Debug)]
struct Storage {
    handle: Cf,
}

// SAFETY: Only immutable completed frames cross threads. The sole writer
// owns the pool and needs exclusive access plus no IOSurface users. Both
// IOSurfaceIsInUse and release may be called from either thread.
unsafe impl Send for Storage {}
unsafe impl Sync for Storage {}

impl Storage {
    fn new(w: u32, h: u32) -> Result<Self> {
        let numbers = [
            Cf::number(w as i32)?,
            Cf::number(h as i32)?,
            Cf::number(4)?,
            Cf::number(i32::from_be_bytes(*b"BGRA"))?,
        ];
        let values = numbers.each_ref().map(Cf::ptr);
        // SAFETY: The four keys and owned CFNumbers remain live through
        // dictionary creation. CF callbacks retain each key and value.
        unsafe {
            let keys = [
                kIOSurfaceWidth,
                kIOSurfaceHeight,
                kIOSurfaceBytesPerElement,
                kIOSurfacePixelFormat,
            ];
            let properties = Cf::created(CFDictionaryCreate(
                ptr::null_mut(),
                keys.as_ptr(),
                values.as_ptr(),
                4,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))?;
            Cf::created(IOSurfaceCreate(properties.ptr())).map(|handle| Self { handle })
        }
    }
}

/// A completed BGRA surface. The producer cannot overwrite a leased slot.
#[derive(Debug, Clone)]
pub struct SurfaceFrame(Arc<Storage>);

impl SurfaceFrame {
    /// Borrowed IOSurfaceRef for CALayer.contents. Keep the lease until
    /// the layer has replaced the surface. Do not write to this object.
    pub fn as_ptr(&self) -> *mut std::ffi::c_void {
        self.0.handle.ptr()
    }
}

struct Target {
    size: (u32, u32),
    surface: Arc<Storage>,
    texture: u32,
    fbo: u32,
}

impl Target {
    fn new(context: &Context, w: u32, h: u32) -> Result<Self> {
        let mut target = Self {
            size: (w, h),
            surface: Arc::new(Storage::new(w, h)?),
            texture: 0,
            fbo: 0,
        };
        // SAFETY: The worker's context is current. We bind plane 0 of our
        // non-planar BGRA surface and own the generated names until Drop.
        unsafe {
            glGenTextures(1, &mut target.texture);
            glBindTexture(RECTANGLE, target.texture);
            let bound = CGLTexImageIOSurface2D(
                context.0.as_ptr(),
                RECTANGLE,
                RGBA,
                w as i32,
                h as i32,
                BGRA,
                UINT_8888_REV,
                target.surface.handle.ptr(),
                0,
            );
            glBindTexture(RECTANGLE, 0);
            if bound != 0 {
                return Err(unavailable("CGLTexImageIOSurface2D"));
            }
            glGenFramebuffers(1, &mut target.fbo);
            glBindFramebuffer(FRAMEBUFFER, target.fbo);
            glFramebufferTexture2D(FRAMEBUFFER, COLOR0, RECTANGLE, target.texture, 0);
            let complete = glCheckFramebufferStatus(FRAMEBUFFER) == COMPLETE;
            glBindFramebuffer(FRAMEBUFFER, 0);
            if !complete || glGetError() != 0 || target.fbo == 0 || target.texture == 0 {
                return Err(unavailable("incomplete surface framebuffer"));
            }
        }
        Ok(target)
    }

    fn available(&mut self) -> bool {
        let Some(buffer) = Arc::get_mut(&mut self.surface) else {
            return false;
        };
        // SAFETY: No other Rust holder can publish this target. The compositor
        // may still reference it after the UI's most recent replacement.
        unsafe { IOSurfaceIsInUse(buffer.handle.ptr()) == 0 }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        // SAFETY: Same worker, still-current context. Zero names are ignored.
        unsafe {
            glDeleteFramebuffers(1, &self.fbo);
            glDeleteTextures(1, &self.texture);
        }
    }
}

unsafe extern "C" fn resolve(_: Handle, name: *const c_char) -> Handle {
    // SAFETY: libmpv provides a NUL-terminated name. OpenGL.framework is
    // linked into this process. -2 is Darwin's RTLD_DEFAULT pseudo-handle.
    unsafe { dlsym((-2isize) as Handle, name) }
}

/// Owns the current context for its entire lifetime. NonNull keeps it
/// thread-affine. The field order releases the callback and GL targets first.
pub struct MacRenderer {
    render: RenderContext,
    targets: Vec<Target>,
    context: Context,
}

impl MacRenderer {
    pub fn new(handle: RenderHandle) -> Result<Self> {
        let context = Context::new()?;
        // Check IOSurface interop before committing the player to this renderer.
        drop(Target::new(&context, 16, 16)?);
        // SAFETY: The dedicated context is current and remains so through Drop.
        let render = unsafe { RenderContext::new_gl(handle, resolve, ptr::null_mut())? };
        Ok(Self {
            render,
            targets: Vec::with_capacity(MAX_SURFACES),
            context,
        })
    }

    pub fn set_update_callback(&mut self, f: impl Fn() + Send + Sync + 'static) {
        self.render.set_update_callback(f);
    }

    pub fn update(&mut self) -> bool {
        // SAFETY: This instance owns the worker's current GL context.
        unsafe { self.render.update() & RenderContext::UPDATE_FRAME != 0 }
    }

    /// Query before rendering. None marks a redraw or no new picture.
    /// A fresh picture has a monotonic deadline in ns, or zero if untimed.
    pub fn next_video_target_ns(&mut self) -> Result<Option<i64>> {
        // SAFETY: same exclusive render-thread access as update().
        unsafe { self.render.next_video_target_ns() }
    }

    pub fn skip_frame(&mut self) -> Result<()> {
        // SAFETY: This instance owns the worker's current GL context.
        unsafe { self.render.skip_frame() }
    }

    /// Returns None on backpressure. Call skip_frame and retry the latest
    /// image later, including when the user has paused playback.
    pub fn render(&mut self, w: u32, h: u32) -> Result<Option<SurfaceFrame>> {
        if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) || w * h > 3840 * 2160 {
            return Err(unavailable("surface dimensions out of bounds"));
        }
        // A downshift must release all obsolete free targets. Old leases,
        // including compositor-held buffers, still count against the cap.
        self.targets
            .retain_mut(|target| target.size == (w, h) || !target.available());
        let index = match self
            .targets
            .iter_mut()
            .position(|target| target.size == (w, h) && target.available())
        {
            Some(i) => i,
            None if self.targets.len() < MAX_SURFACES => self.targets.len(),
            None => return Ok(None),
        };
        if index == self.targets.len() {
            self.targets.push(Target::new(&self.context, w, h)?);
        }
        let target = &self.targets[index];
        // SAFETY: Complete framebuffer in the current CGL context. The
        // consumer reads row zero at the top. Finish before sharing with CA.
        unsafe {
            self.render
                .render_gl(target.fbo as i32, w as i32, h as i32, false, false)?;
            glFinish();
            if glGetError() != 0 {
                return Err(unavailable("CGL render failed"));
            }
        }
        Ok(Some(SurfaceFrame(Arc::clone(&target.surface))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resolution_change_reclaims_unused_slots_but_keeps_leases() -> Result<()> {
        let mut mpv = crate::Mpv::create()?;
        for (name, value) in [
            ("terminal", "no"),
            ("config", "no"),
            ("vo", "libmpv"),
            ("ao", "null"),
        ] {
            mpv.set_option(name, value)?;
        }
        mpv.initialize()?;
        let mut renderer = match MacRenderer::new(RenderHandle::new(Arc::new(mpv))) {
            Ok(renderer) => renderer,
            Err(_) if std::env::var_os("IRIS_TEST_REQUIRE_SURFACE").is_none() => return Ok(()),
            Err(err) => return Err(err),
        };
        let mut held = Vec::new();
        for _ in 0..MAX_SURFACES {
            held.push(renderer.render(512, 288)?.unwrap());
        }
        held.truncate(1);
        let next = renderer.render(64, 36)?.unwrap();
        assert_eq!(renderer.targets.len(), 2);
        assert_eq!(renderer.targets[0].surface.handle.ptr(), held[0].as_ptr());
        drop(held);
        let second = renderer.render(64, 36)?.unwrap();
        assert_ne!(next.as_ptr(), second.as_ptr());
        assert!(
            renderer
                .targets
                .iter()
                .all(|target| target.size == (64, 36))
        );
        Ok(())
    }
}
