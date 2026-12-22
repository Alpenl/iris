//! Eager Win32 formats. Allocate and fill the movable blocks before opening
//! the clipboard. Windows assumes ownership only after SetClipboardData succeeds.
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use image::{DynamicImage, RgbaImage};
use iris_core::settings::ScreenshotFormat;
use windows_sys::Win32::Foundation::{
    ERROR_SUCCESS, GetLastError, GlobalFree, HGLOBAL, SetLastError,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardSequenceNumber,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP};

use super::{PhotoPixels, hwnd};
use crate::platform::photo_transfer::{Target, encode};

pub(in crate::platform) fn native_rgba(pixels: &PhotoPixels) -> Option<DynamicImage> {
    // WIC supplies source-order premultiplied BGRA. The viewport ordinarily
    // applies EXIF on the GPU, so bake it into exported pixels exactly once.
    let (w, h) = pixels.storage_size();
    let mut rgba = pixels.bgra.to_vec();
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a == 0 {
            px.fill(0);
        } else if a < 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
        px.swap(0, 2);
    }
    let mut image = DynamicImage::ImageRgba8(RgbaImage::from_raw(w, h, rgba)?);
    image.apply_orientation(image::metadata::Orientation::from_exif(
        pixels.exif.to_exif_orientation() as u8,
    )?);
    Some(image)
}

struct Global(HGLOBAL);

// SAFETY: a movable block is process-owned and not thread-affine. It leaves
// the worker fully initialized and unlocked, with one owner and no aliases.
unsafe impl Send for Global {}

impl Global {
    fn new(size: usize, write: impl FnOnce(&mut [u8])) -> Option<Self> {
        // SAFETY: the mutable slice is bounded by the zeroed allocation and
        // borrowed only while locked. On failure Drop releases our block.
        unsafe {
            let raw = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size);
            if raw.is_null() {
                return None;
            }
            let block = Self(raw);
            let bytes = GlobalLock(raw);
            if bytes.is_null() {
                return None;
            }
            write(std::slice::from_raw_parts_mut(bytes.cast::<u8>(), size));
            GlobalUnlock(raw);
            Some(block)
        }
    }

    fn give(mut self, format: u32) -> bool {
        // SAFETY: the caller owns the open clipboard. On success, clear our
        // handle so only Windows may free it, even if a later format fails.
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            return false;
        }
        self.0 = ptr::null_mut();
        true
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: ownership has not been transferred to the OS.
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}

const HEADER: usize = 124;
const DIB_HEADER: usize = 40;

/// BITMAPV5HEADER followed directly by straight BGRA rows, top first. Alpha
/// has an explicit mask. The sRGB declaration needs no private colour profile.
fn dibv5(dst: &mut [u8], image: &RgbaImage) {
    let (w, h) = image.dimensions();
    dst[..HEADER].fill(0);
    for (offset, value) in [
        (0, HEADER as u32),
        (4, w),
        (8, (-(h as i32)) as u32),
        (12, 1 | (32 << 16)),
        (16, 3),
        (20, image.len() as u32),
        (40, 0x00ff0000),
        (44, 0x0000ff00),
        (48, 0x000000ff),
        (52, 0xff000000),
        (56, 0x73524742),
        (108, 4),
    ] {
        dst[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let (pixels, _) = dst[HEADER..].as_chunks_mut::<4>();
    for (dest, pixel) in pixels.iter_mut().zip(image.pixels()) {
        let [r, g, b, a] = pixel.0;
        *dest = [b, g, r, a];
    }
}

/// Classic bottom-up 32bpp `BI_RGB` `BITMAPINFOHEADER` (`CF_DIB`) for broad
/// compatibility with Windows 11 Clipboard History (`Win+V`) and GDI apps that
/// reject or mis-synthesize top-down `BI_BITFIELDS` `CF_DIBV5` payloads (#313).
fn dib(dst: &mut [u8], image: &RgbaImage) {
    let (w, h) = image.dimensions();
    dst[..DIB_HEADER].fill(0);
    for (offset, value) in [
        (0, DIB_HEADER as u32),
        (4, w),
        (8, h),
        (12, 1 | (32 << 16)),
        (16, 0),
        (20, image.len() as u32),
    ] {
        dst[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let row_len = w as usize;
    let (pixels, _) = dst[DIB_HEADER..].as_chunks_mut::<4>();
    for y in 0..h as usize {
        let src_y = h as usize - 1 - y;
        let dst_row = &mut pixels[y * row_len..(y + 1) * row_len];
        for (x, dest) in dst_row.iter_mut().enumerate() {
            let [r, g, b, a] = image.get_pixel(x as u32, src_y as u32).0;
            if a == 255 {
                *dest = [b, g, r, 255];
            } else {
                let alpha = u32::from(a);
                let blend =
                    |c: u8| ((u32::from(c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
                *dest = [blend(b), blend(g), blend(r), 255];
            }
        }
    }
}

fn drop_files(path: &Path) -> Option<Vec<u8>> {
    let wide: Vec<_> = path.as_os_str().encode_wide().collect();
    if !path.is_absolute() || wide.contains(&0) {
        return None;
    }
    // DROPFILES.pFiles = sizeof(DROPFILES), fWide = TRUE. Terminate each
    // UTF-16 filename and the entire list, without a lossy UTF-8 round trip.
    let mut bytes = Vec::with_capacity(20 + (wide.len() + 2) * 2);
    bytes.extend([20u32, 0, 0, 0, 1].into_iter().flat_map(u32::to_le_bytes));
    bytes.extend(wide.into_iter().chain([0, 0]).flat_map(u16::to_le_bytes));
    Some(bytes)
}

pub(crate) struct ClipboardData(Vec<(u32, Global)>);

impl ClipboardData {
    pub(crate) fn image(image: &RgbaImage) -> Option<Self> {
        // SAFETY: a constant NUL-terminated registered format name.
        let format = unsafe { RegisterClipboardFormatW(windows::core::w!("PNG").0) };
        if format == 0 {
            return None;
        }
        let png = encode(image, ScreenshotFormat::Png)?;
        let png = Global::new(png.len(), |dst| dst.copy_from_slice(&png))?;
        let dib_v5 = Global::new(HEADER + image.len(), |dst| dibv5(dst, image))?;
        let dib_std = Global::new(DIB_HEADER + image.len(), |dst| dib(dst, image))?;
        Some(Self(vec![
            (format, png),
            (CF_DIBV5.into(), dib_v5),
            (CF_DIB.into(), dib_std),
        ]))
    }

    pub(crate) fn file(path: &Path) -> Option<Self> {
        let bytes = drop_files(path)?;
        let drop = Global::new(bytes.len(), |dst| dst.copy_from_slice(&bytes))?;
        Some(Self(vec![(CF_HDROP.into(), drop)]))
    }
}

// A fresh Windows desktop can have sequence zero. Zero can also mean
// access denied. Accept it only while holding the clipboard and observing
// end-of-enumeration before the first format, never on a Win32 error.
fn opened_revision() -> Option<u64> {
    // SAFETY: both callers hold the clipboard. No data handles are read.
    unsafe {
        let sequence = GetClipboardSequenceNumber();
        if sequence != 0 {
            return Some(sequence.into());
        }
        SetLastError(ERROR_SUCCESS);
        (EnumClipboardFormats(0) == 0 && GetLastError() == ERROR_SUCCESS).then_some(0)
    }
}

pub(in crate::platform) fn revision(_target: &Target) -> Option<u64> {
    // SAFETY: a null owner is sufficient for a read-only probe. Only
    // publication with the actual window handle may empty the clipboard.
    unsafe {
        let sequence = GetClipboardSequenceNumber();
        if sequence != 0 {
            return Some(sequence.into());
        }
        if OpenClipboard(ptr::null_mut()) == 0 {
            return None;
        }
        let revision = opened_revision();
        if CloseClipboard() == 0 {
            return None;
        }
        revision
    }
}

pub(in crate::platform) fn publish(
    _target: &Target,
    expected: u64,
    window: &gpui::Window,
    content: ClipboardData,
) -> bool {
    let Some(owner) = hwnd(window) else {
        return false;
    };
    // SAFETY: the GPUI window remains valid for this synchronous callback.
    // Recheck after obtaining exclusive access, before clearing anything.
    unsafe {
        if OpenClipboard(owner.0) == 0 {
            return false;
        }
        let ok = opened_revision() == Some(expected)
            && EmptyClipboard() != 0
            && content
                .0
                .into_iter()
                .all(|(format, block)| block.give(format));
        CloseClipboard() != 0 && ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_transfer_dib_rows_masks_and_alpha_are_unambiguous() {
        let image = RgbaImage::from_raw(1, 2, vec![255, 255, 0, 128, 0, 0, 255, 255]).unwrap();
        let mut data = [0xab; HEADER + 8];
        dibv5(&mut data, &image);
        let field = |i| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        assert_eq!((field(0), field(4), field(8) as i32), (124, 1, -2));
        assert_eq!((field(12), field(16), field(20)), (32 << 16 | 1, 3, 8));
        assert_eq!(
            (field(40), field(52), field(56)),
            (0xff0000, 0xff000000, 0x73524742)
        );
        assert_eq!(field(112), 0);
        assert_eq!(field(116), 0);
        assert_eq!(&data[HEADER..], [0, 255, 255, 128, 255, 0, 0, 255]);
    }

    #[test]
    fn photo_transfer_cf_dib_is_bottom_up_bi_rgb_and_preserves_opaque_pixels() {
        let image = RgbaImage::from_raw(1, 2, vec![255, 0, 0, 255, 0, 0, 255, 128]).unwrap();
        let mut data = [0xab; DIB_HEADER + 8];
        dib(&mut data, &image);
        let field = |i| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        assert_eq!((field(0), field(4), field(8) as i32), (40, 1, 2));
        assert_eq!((field(12), field(16), field(20)), (32 << 16 | 1, 0, 8));
        // Bottom row (y=1: blue @ 50% alpha blended over white -> [127, 127, 255]) comes first,
        // then top row (y=0: opaque red -> BGRA [0, 0, 255, 255]).
        assert_eq!(&data[DIB_HEADER..], [255, 127, 127, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn photo_transfer_file_drop_uses_full_utf16_and_double_terminator() {
        let path = Path::new(r"C:\Album #1\挑片 é🪴.jpg");
        let data = drop_files(path).unwrap();
        assert_eq!(data[0], 20);
        assert_eq!(data[16], 1);
        let words = data[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect::<Vec<_>>();
        assert_eq!(&words[words.len() - 2..], [0, 0]);
        assert_eq!(
            String::from_utf16(&words[..words.len() - 2]).unwrap(),
            path.to_str().unwrap()
        );
        assert!(drop_files(Path::new("image.jpg")).is_none());
    }
}
