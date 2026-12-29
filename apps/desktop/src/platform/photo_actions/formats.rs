/// A single NUL-terminated file path in a wide DROPFILES list. Reject
/// embedded delimiters so one review can never transfer multiple paths.
pub(super) fn file_list(wide: &[u16]) -> Option<Vec<u8>> {
    let (&0, name) = wide.split_last()? else {
        return None;
    };
    if name.is_empty() || name.contains(&0) {
        return None;
    }
    let mut bytes = Vec::with_capacity(20 + 2 * (wide.len() + 1));
    bytes.extend([20_u32, 0, 0, 0, 1].into_iter().flat_map(u32::to_le_bytes));
    bytes.extend(wide.iter().copied().chain([0]).flat_map(u16::to_le_bytes));
    Some(bytes)
}

/// Top-down straight-alpha BGRA. Use the exact rows displayed by the window.
pub(super) fn dib_header(width: u32, height: u32, length: usize) -> Option<[u8; 124]> {
    if width == 0
        || height == 0
        || height > i32::MAX as u32
        || usize::try_from(width.checked_mul(height)?.checked_mul(4)?).ok()? != length
    {
        return None;
    }
    let mut bytes = [0; 124];
    for (offset, value) in [
        (0, 124_u32),
        (4, width),
        (8, (-(height as i32)) as u32),
        (12, 1 | (32 << 16)),
        (16, 3),
        (20, length as u32),
        (40, 0x00ff0000),
        (44, 0x0000ff00),
        (48, 0x000000ff),
        (52, 0xff000000),
        (56, 0x73524742),
        (108, 4),
    ] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_wide_path_only_and_exact_double_termination() {
        let path = "C:\\旅行\\一.png";
        let wide = path.encode_utf16().chain([0]).collect::<Vec<_>>();
        let bytes = file_list(&wide).unwrap();
        assert_eq!(&bytes[..4], &20_u32.to_le_bytes());
        assert_eq!(&bytes[16..20], &1_u32.to_le_bytes());
        assert_eq!(
            &bytes[20..],
            path.encode_utf16()
                .chain([0, 0])
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        assert!(file_list(&[1, 0, 2, 0]).is_none());
        assert!(file_list(&[1, 2]).is_none());
        assert!(file_list(&[0]).is_none());
    }

    #[test]
    fn clipboard_bitmap_rows_are_top_down_and_alpha_is_explicit() {
        let header = dib_header(2, 3, 24).unwrap();
        assert_eq!(&header[8..12], &(-3_i32).to_le_bytes());
        assert_eq!(&header[20..24], &24_u32.to_le_bytes());
        assert_eq!(&header[52..56], &0xff000000_u32.to_le_bytes());
        assert!(dib_header(2, 3, 23).is_none());
        assert!(dib_header(u32::MAX, 1, 4).is_none());
    }
}
