//! Uncompressed Windows bitmaps. Validate the entire row and palette layout
//! before expanding packed samples. Never open a linked V5 colour profile.
use super::{CancelToken, Error, Pixels, buffer, decoded, pixel_count};

// A packed 1-bit source can expand 32-fold. Keep a single expanded bitmap
// inside the desktop photo surface budget even when the input is tiny.
const MAX_RGBA: usize = 200 * 1024 * 1024;
const BI_RGB: u32 = 0;

pub(super) fn decode(data: &[u8], stop: &CancelToken) -> Result<Option<Pixels>, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    let head = data.first_chunk::<54>().ok_or(Error::ImageUnsupported)?;
    let word = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]);
    let dword = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let dib = dword(14) as usize;
    let bits = usize::from(word(28));
    if !matches!(dib, 40 | 108 | 124)
        || !matches!(bits, 1 | 4 | 8 | 16 | 24 | 32)
        || dword(30) != BI_RGB
    {
        return Err(Error::ImageUnsupported);
    }
    let width = dword(18) as i32;
    let height = dword(22) as i32;
    if !head.starts_with(b"BM") || dword(2) as usize != data.len() || word(26) != 1 || width <= 0 {
        return Err(Error::Open);
    }
    let size = (width as u32, height.unsigned_abs());
    let count = pixel_count(size)?;
    if count > MAX_RGBA / 4 {
        return Err(Error::ImageLimit);
    }
    let offset = dword(10) as usize;
    let table = data.get(14 + dib..offset).ok_or(Error::Open)?;
    // Only the two system-defined RGB spaces can be interpreted directly.
    // Unsupported or linked profiles must not silently become sRGB.
    if dib >= 108 {
        let space = u32::from_le_bytes([data[70], data[71], data[72], data[73]]);
        if !matches!(space, 0x7352_4742 | 0x5769_6e20) {
            return Err(Error::ImageProfile);
        }
    }
    let used = dword(46) as usize;
    let entries = if bits <= 8 && used == 0 {
        1 << bits
    } else {
        used
    };
    if (bits <= 8 && entries > 1 << bits) || entries > table.len() / 4 {
        return Err(Error::Open);
    }
    let palette = &table.as_chunks::<4>().0[..entries];
    let (w, h) = (size.0 as usize, size.1 as usize);
    let stride = (w * bits).div_ceil(32) * 4;
    let bytes = stride.checked_mul(h).ok_or(Error::ImageLimit)?;
    let declared = dword(34) as usize;
    let rows = data[offset..].get(..bytes).ok_or(Error::Open)?;
    if declared != 0 && declared != bytes {
        return Err(Error::Open);
    }
    let mut raw = buffer(count * 4)?;
    let mut has_alpha = false;
    for (y, row) in raw.as_chunks_mut::<4>().0.chunks_exact_mut(w).enumerate() {
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        let source = if height > 0 { h - 1 - y } else { y };
        let scan = &rows[source * stride..][..stride];
        match bits {
            1 | 4 | 8 => {
                let mask = (1usize << bits) - 1;
                for (x, dst) in row.iter_mut().enumerate() {
                    let bit = x * bits;
                    let index = (usize::from(scan[bit / 8]) >> (8 - bits - bit % 8)) & mask;
                    let &[b, g, r, _] = palette.get(index).ok_or(Error::Open)?;
                    *dst = [r, g, b, 255];
                }
            }
            16 => {
                // BI_RGB packs three five-bit samples, high bit unused.
                let expand = |v: u16| {
                    let n = (v & 31) as u8;
                    (n << 3) | (n >> 2)
                };
                for (dst, &pair) in row.iter_mut().zip(scan.as_chunks::<2>().0) {
                    let rgb = u16::from_le_bytes(pair);
                    *dst = [expand(rgb >> 10), expand(rgb >> 5), expand(rgb), 255];
                }
            }
            24 => {
                for (dst, &[b, g, r]) in row.iter_mut().zip(scan.as_chunks::<3>().0) {
                    *dst = [r, g, b, 255];
                }
            }
            32 => {
                for (dst, &[b, g, r, a]) in row.iter_mut().zip(scan.as_chunks::<4>().0) {
                    has_alpha |= a != 0;
                    *dst = [r, g, b, a];
                }
            }
            _ => unreachable!(),
        }
    }
    // Some writers use the spare byte for alpha, others leave it zero on
    // every pixel. Make the decision for the entire image before resampling.
    if bits == 32 && !has_alpha {
        for row in raw.as_chunks_mut::<4>().0.chunks_exact_mut(w) {
            if stop.is_cancelled() {
                return Err(Error::Closed);
            }
            for pixel in row {
                pixel[3] = 255;
            }
        }
    }
    decoded(size, 1, raw, None, stop)
}
