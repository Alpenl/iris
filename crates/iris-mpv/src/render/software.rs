//! Bounded software presentation for a desktop without a usable GPU video backend.

use std::ffi::c_int;

use super::{END_PARAM, RenderContext, RenderHandle, param, param_ptr};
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
            param_ptr(
                sys::MPV_RENDER_PARAM_API_TYPE,
                c"sw".as_ptr().cast_mut().cast(),
            ),
            END_PARAM,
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
        // bgr0 requires a 4-byte-aligned address. System allocators already
        // align >= 4-byte buffers; fall back to a +3 pad only if unaligned.
        let mut frame = Vec::<u8>::with_capacity(bytes);
        let fast_aligned = frame.as_ptr().align_offset(4) == 0;
        let (ptr, offset) = if fast_aligned {
            (frame.as_mut_ptr(), 0)
        } else {
            frame = vec![0u8; bytes + 3];
            let off = frame.as_ptr().align_offset(4);
            (frame[off..].as_mut_ptr(), off)
        };
        let mut params = [
            param_ptr(sys::MPV_RENDER_PARAM_SW_SIZE, size.as_mut_ptr().cast()),
            param_ptr(
                sys::MPV_RENDER_PARAM_SW_FORMAT,
                c"bgr0".as_ptr().cast_mut().cast(),
            ),
            param(sys::MPV_RENDER_PARAM_SW_STRIDE, &mut stride),
            param_ptr(sys::MPV_RENDER_PARAM_SW_POINTER, ptr.cast()),
            param(sys::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME, &mut block),
            END_PARAM,
        ];
        // SAFETY: layout bounds the signed sizes, row stride and writable storage;
        // all parameters live through this synchronous call, with an INVALID terminator.
        check(
            unsafe { sys::mpv_render_context_render(self.0.ctx, params.as_mut_ptr()) },
            || "mpv_render_context_render(sw)".into(),
        )?;
        if fast_aligned {
            // SAFETY: `mpv_render_context_render` synchronously wrote `height * stride == bytes` bytes.
            unsafe { frame.set_len(bytes) };
        }
        // bgr0 leaves its fourth byte unspecified. Normalize it with 4-byte word ORs.
        let mask = u32::from_ne_bytes([0, 0, 0, 0xFF]);
        // SAFETY: `ptr` is 4-byte-aligned and `bytes` is a multiple of 4 within `frame`.
        let words = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u32>(), bytes / 4) };
        for word in words {
            *word |= mask;
        }
        if offset != 0 {
            frame.copy_within(offset..offset + bytes, 0);
            frame.truncate(bytes);
        }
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
