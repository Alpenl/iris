use std::io::{self, ErrorKind};

fn validate_dims(width: u32, height: u32, bgra: &[u8]) -> io::Result<usize> {
    let count = u64::from(width) * u64::from(height);
    if !(1..=8192).contains(&width)
        || !(1..=8192).contains(&height)
        || count > 16 * 1024 * 1024
        || count * 4 != bgra.len() as u64
    {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(count as usize)
}

fn alloc_exact(len: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(io::Error::other)?;
    out.resize(len, 0);
    Ok(out)
}

#[inline]
fn swap_bgra_u64(v: u64) -> u64 {
    (v & 0xFF00_FF00_FF00_FF00)
        | ((v & 0x00FF_0000_00FF_0000) >> 16)
        | ((v & 0x0000_00FF_0000_00FF) << 16)
}

/// GPUI holds straight-alpha BGRA in an RGBA container. Do not round-trip
/// through a solid background or through the lossy original codec.
pub(super) fn rgba(width: u32, height: u32, bgra: &[u8]) -> io::Result<Vec<u8>> {
    validate_dims(width, height, bgra)?;
    let mut pixels = alloc_exact(bgra.len())?;
    let ((src8, src_rem), (dst8, dst_rem)) = (bgra.as_chunks::<8>(), pixels.as_chunks_mut::<8>());
    for (dst, &src) in dst8.iter_mut().zip(src8) {
        *dst = swap_bgra_u64(u64::from_le_bytes(src)).to_le_bytes();
    }
    if let ([b, g, r, a], [d0, d1, d2, d3]) = (src_rem, dst_rem) {
        (*d0, *d1, *d2, *d3) = (*r, *g, *b, *a);
    }
    Ok(pixels)
}

/// Direct single-pass BGRA -> tight 24-bit RGB conversion for JPEG export.
pub(super) fn rgb(width: u32, height: u32, bgra: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = alloc_exact(validate_dims(width, height, bgra)? * 3)?;
    for (dst, &[b, g, r, _]) in out
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(bgra.as_chunks::<4>().0)
    {
        *dst = [r, g, b];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_alpha_and_hidden_color_survive_channel_order_conversion() {
        let input = [81, 23, 9, 128, 5, 1, 251, 0, 10, 20, 30, 40];
        assert_eq!(
            rgba(3, 1, &input).unwrap(),
            [9, 23, 81, 128, 251, 1, 5, 0, 30, 20, 10, 40]
        );
        assert_eq!(
            rgb(3, 1, &input).unwrap(),
            [9, 23, 81, 251, 1, 5, 30, 20, 10]
        );
        assert_eq!(input[0], 81);
    }

    #[test]
    fn reject_partial_overlong_and_out_of_budget_frames() {
        assert!(rgba(1, 1, &[0; 3]).is_err());
        assert!(rgba(1, 1, &[0; 8]).is_err());
        assert!(rgba(0, 1, &[]).is_err());
        assert!(rgba(u32::MAX, u32::MAX, &[]).is_err());
        assert!(rgba(8193, 1, &[0; 8193 * 4]).is_err());
    }
}
