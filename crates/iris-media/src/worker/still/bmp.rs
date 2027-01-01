//! Uncompressed Windows bitmaps. Validate the entire row and palette layout
//! before expanding packed samples. Never open a linked V5 colour profile.
use super::{
    CancelToken, Error, Pixels, Purpose, Reservation, buffer, decoded, pixel_count, thumbnail,
};

const TILE_SCRATCH: usize = 512 << 10;
const BI_RGB: u32 = 0;

/// Reserve before snapshotting. At most 256 KiB for a source scanline,
/// 100 KiB for the output and 32 KiB for the 160-column sampler.
pub(super) fn workspace(
    header: &[u8],
    length: u64,
    purpose: Purpose,
) -> Result<Option<Reservation>, Error> {
    if purpose != Purpose::Tile || !header.starts_with(b"BM") {
        return Ok(None);
    }
    let charge = length
        .checked_add(TILE_SCRATCH as u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(Error::ImageLimit)?;
    Reservation::new(charge, purpose).map(Some)
}

pub(super) fn decode(
    data: &[u8],
    purpose: Purpose,
    stop: &CancelToken,
) -> Result<Option<Pixels>, Error> {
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
    // A packed 1-bit bitmap can expand 32-fold. Keep the foreground and
    // gallery on the same supported dimensions, even for tiny inputs.
    if count > super::SINGLE_WORKSPACE / 4 {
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
    // An all-zero fourth byte in BI_RGB means padding. Decide across the
    // entire bitmap before emitting any pixels, including transparent rows.
    let mut has_alpha = false;
    if bits == 32 {
        for scan in rows.chunks_exact(stride) {
            if stop.is_cancelled() {
                return Err(Error::Closed);
            }
            if scan.as_chunks::<4>().0.iter().any(|p| p[3] != 0) {
                has_alpha = true;
                break;
            }
        }
    }
    let unpack = |y: usize, row: &mut [[u8; 4]]| {
        let source = if height > 0 { h - 1 - y } else { y };
        let scan = &rows[source * stride..][..stride];
        match bits {
            1 | 4 | 8 => {
                let mask = (1usize << bits) - 1;
                for (x, dst) in row.iter_mut().enumerate() {
                    let bit = x * bits;
                    let index = (usize::from(scan[bit / 8]) >> (8 - bits - bit % 8)) & mask;
                    let &[b, g, r, _] = palette.get(index)?;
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
                    *dst = [r, g, b, if has_alpha { a } else { 255 }];
                }
            }
            _ => unreachable!(),
        }
        Some(())
    };
    let tile = thumbnail::tile_size(size);
    if purpose == Purpose::Tile && tile != size {
        let raw = thumbnail::sample_rgba_rows(size, tile, || stop.is_cancelled(), unpack)
            .ok_or_else(|| {
                if stop.is_cancelled() {
                    Error::Closed
                } else {
                    Error::Open
                }
            })?;
        return decoded(tile, 1, raw, None, stop);
    }
    let mut raw = buffer(count * 4)?;
    for (y, row) in raw.as_chunks_mut::<4>().0.chunks_exact_mut(w).enumerate() {
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        unpack(y, row).ok_or(Error::Open)?;
    }
    decoded(size, 1, raw, None, stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_bitmap_snapshots_share_the_tile_budget_before_allocation() {
        let packed = workspace(b"BM", 6_553_662, Purpose::Tile).unwrap().unwrap();
        assert_eq!(packed.0, 6_553_662 + TILE_SCRATCH);
        let full = super::super::SINGLE_WORKSPACE as u64;
        for len in [full - TILE_SCRATCH as u64, full, u64::MAX] {
            assert!(matches!(
                workspace(b"BM", len, Purpose::Tile),
                Err(Error::ImageLimit)
            ));
        }
        assert!(workspace(b"BM", full, Purpose::Viewer).unwrap().is_none());
        assert!(
            workspace(b"BM", full, Purpose::Reference)
                .unwrap()
                .is_none()
        );
    }
}
