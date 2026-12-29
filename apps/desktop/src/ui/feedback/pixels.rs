//! Reject oversized canvases before reading the rest of a PNG. The image
//! decoder remains responsible for checking the entire image and chunk CRCs.
pub(crate) fn dimensions(bytes: &[u8]) -> Option<[u32; 2]> {
    let raw = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?;
    let w = u32::from_be_bytes(raw.get(..4)?.try_into().ok()?);
    let h = u32::from_be_bytes(raw.get(4..8)?.try_into().ok()?);
    ((1..=8192).contains(&w)
        && (1..=8192).contains(&h)
        && u64::from(w) * u64::from(h) <= 8 * 1024 * 1024)
        .then_some([w, h])
}

/// Re-encode exactly the visible result on white. RGB in transparent areas
/// and hidden alpha channels cannot survive into a user's attachment.
pub(crate) fn flatten(bytes: &mut [u8]) {
    for pixel in bytes.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        }
        pixel[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes
    }

    #[test]
    fn reject_oversized_or_forged_dimensions_before_decoding() {
        assert_eq!(dimensions(&header(3840, 2160)), Some([3840, 2160]));
        for (w, h) in [
            (0, 1),
            (1, 0),
            (1, 8193),
            (8193, 1),
            (4096, 4096),
            (u32::MAX, u32::MAX),
        ] {
            assert_eq!(dimensions(&header(w, h)), None);
        }
        assert_eq!(dimensions(&header(1, 1)[..23]), None);
        let mut forged = header(1, 1);
        forged[12] = b'x';
        assert_eq!(dimensions(&forged), None);
    }

    #[test]
    fn hidden_pixel_channels_are_erased_and_the_display_is_bgra() {
        let mut bytes = [45, 63, 89, 0, 4, 6, 9, 255, 255, 0, 0, 128];
        flatten(&mut bytes);
        assert_eq!(
            bytes,
            [255, 255, 255, 255, 4, 6, 9, 255, 255, 127, 127, 255]
        );
        for pixel in bytes.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        assert_eq!(&bytes[4..8], &[9, 6, 4, 255]);
    }
}
