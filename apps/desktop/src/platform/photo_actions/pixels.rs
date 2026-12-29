use std::io::{self, ErrorKind};

/// GPUI holds straight-alpha BGRA in an RGBA container. Do not round-trip
/// through a solid background or through the lossy original codec.
pub(super) fn rgba(width: u32, height: u32, bgra: &[u8]) -> io::Result<Vec<u8>> {
    let count = u64::from(width) * u64::from(height);
    if !(1..=8192).contains(&width)
        || !(1..=8192).contains(&height)
        || count > 16 * 1024 * 1024
        || count * 4 != bgra.len() as u64
    {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(bgra.len())
        .map_err(io::Error::other)?;
    pixels.extend_from_slice(bgra);
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_alpha_and_hidden_color_survive_channel_order_conversion() {
        let input = [81, 23, 9, 128, 5, 1, 251, 0];
        assert_eq!(rgba(2, 1, &input).unwrap(), [9, 23, 81, 128, 251, 1, 5, 0]);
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
