//! Bounded software presentation for a desktop without a usable GPU video backend.

use std::ffi::c_int;
use std::ptr;

use super::{RenderContext, RenderHandle};
use crate::{Error, Result, check, sys};

/// Output limits apply after scaling, independently of the input resolution.
const MAX_EDGE: u32 = 4096;
const MAX_FRAME_BYTES: usize = 1920 * 1080 * 4;

fn layout(width: u32, height: u32) -> Result<(usize, usize)> {
    let invalid = || Error {
        code: sys::MPV_ERROR_INVALID_PARAMETER,
        context: "software render dimensions out of bounds".into(),
    };
    if !(1..=MAX_EDGE).contains(&width) || !(1..=MAX_EDGE).contains(&height) {
        return Err(invalid());
    }
    let stride = (width as usize).checked_mul(4).ok_or_else(invalid)?;
    let bytes = stride
        .checked_mul(height as usize)
        .filter(|&n| n <= MAX_FRAME_BYTES)
        .ok_or_else(invalid)?;
    Ok((stride, bytes))
}

/// Serial software renderer. Drive it on a media thread using asynchronous client
/// commands and nonblocking events. Drop it before terminating the player.
pub struct SoftwareRenderer(RenderContext);

impl SoftwareRenderer {
    /// Create after initializing the client with vo=libmpv and before loading video.
    pub fn new(mpv: RenderHandle) -> Result<Self> {
        // This fallback needs no decoder texture allocation or advanced control.
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_API_TYPE,
                data: c"sw".as_ptr().cast_mut().cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: the SW API needs only its NUL-terminated name and the sentinel.
        unsafe { RenderContext::create(mpv, &mut params, "sw").map(Self) }
    }

    /// Only signal from this callback. It may run immediately on an mpv thread.
    pub fn set_update_callback(&mut self, f: impl Fn() + Send + Sync + 'static) {
        self.0.set_update_callback(f);
    }

    /// Consume coalesced notifications and tell the caller whether to draw.
    pub fn update(&mut self) -> bool {
        // SAFETY: this context is software-only and used exclusively.
        unsafe { self.0.update() & RenderContext::UPDATE_FRAME != 0 }
    }

    /// Query after an update, before consuming the pending image.
    pub fn next_is_video(&mut self) -> Result<bool> {
        // SAFETY: same exclusive render-thread access as update().
        unsafe { self.0.next_is_video() }
    }

    /// Return tightly packed opaque BGRA. Dimensions are non-zero, with at most
    /// 1920 × 1080 pixels in total and at most 4096 pixels per edge.
    pub fn render(&mut self, width: u32, height: u32) -> Result<Vec<u8>> {
        let (mut stride, bytes) = layout(width, height)?;
        let mut size = [width as c_int, height as c_int];
        let mut block: c_int = 0;
        // bgr0 requires a 4-byte-aligned address even for a byte slice.
        let mut frame = vec![0u8; bytes + 3];
        let offset = frame.as_ptr().align_offset(4);
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_SW_SIZE,
                data: size.as_mut_ptr().cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_SW_FORMAT,
                data: c"bgr0".as_ptr().cast_mut().cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_SW_STRIDE,
                data: ptr::from_mut(&mut stride).cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_SW_POINTER,
                data: frame[offset..].as_mut_ptr().cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: ptr::from_mut(&mut block).cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: layout bounds the signed sizes, row stride and writable storage;
        // all parameters live through this synchronous call, with an INVALID terminator.
        check(
            unsafe { sys::mpv_render_context_render(self.0.ctx, params.as_mut_ptr()) },
            || "mpv_render_context_render(sw)".into(),
        )?;
        // bgr0 leaves its fourth byte unspecified. Normalize it before copying
        // or exposing the result to an alpha-compositing renderer.
        for pixel in frame[offset..offset + bytes].as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        if offset != 0 {
            frame.copy_within(offset..offset + bytes, 0);
        }
        frame.truncate(bytes);
        Ok(frame)
    }

    /// Service an update while the surface is hidden or unavailable.
    pub fn skip_frame(&mut self) -> Result<()> {
        // SAFETY: software contexts have no GL thread or device preconditions.
        unsafe { self.0.skip_frame() }
    }

    /// If presentation timing is reported, report every presentation or skip.
    pub fn report_swap(&self) {
        self.0.report_swap();
    }
}

#[cfg(test)]
mod tests {
    use super::layout;

    #[test]
    fn checks_geometry_before_allocating_or_calling_mpv() {
        assert_eq!(layout(1, 1).unwrap(), (4, 4));
        assert_eq!(layout(65, 32).unwrap(), (260, 8320));
        assert_eq!(layout(1080, 1920).unwrap(), (4320, 8_294_400));
        assert!(layout(1920, 1081).is_err());
        assert!(layout(4097, 1).is_err());
        assert!(layout(u32::MAX, u32::MAX).is_err());
    }
}
