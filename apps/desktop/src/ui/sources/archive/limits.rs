//! Desktop preview is narrower than an archive's general member allowance.
//! Keep the compressed transfer and expanded memory budgets independent.
pub(super) const BYTES: usize = 8 * 1024 * 1024;
pub(super) const TEXT: usize = 16 * 1024;
pub(super) const SIDE: u32 = 8192;

pub(super) fn member(size: u64, packed: u64) -> bool {
    size > 0 && size <= BYTES as u64 && packed > 0 && packed <= BYTES as u64
}

pub(super) fn dimensions(width: u32, height: u32) -> bool {
    (1..=SIDE).contains(&width)
        && (1..=SIDE).contains(&height)
        && u64::from(width) * u64::from(height) <= 8_000_000
}

pub(super) fn text_shape(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= TEXT
        && text.lines().count() <= 512
        && text.lines().all(|line| line.chars().count() <= 512)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neither_a_small_expansion_nor_a_small_transfer_waives_the_other_limit() {
        let max = BYTES as u64;
        assert!(member(max, max));
        for size in [0, max + 1, u64::MAX] {
            assert!(!member(size, 12));
            assert!(!member(12, size));
        }
    }

    #[test]
    fn pixel_and_axis_limits_precede_any_decode_allocation() {
        assert!(dimensions(2000, 4000));
        assert!(dimensions(SIDE, 1));
        for (w, h) in [(0, 1), (2001, 4000), (SIDE + 1, 2), (u32::MAX, u32::MAX)] {
            assert!(!dimensions(w, h));
            assert!(!dimensions(h, w));
        }
    }

    #[test]
    fn text_caps_bound_bytes_line_count_and_long_unbroken_fields() {
        assert!(text_shape(&"中\n".repeat(512)));
        assert!(!text_shape(&"a\n".repeat(513)));
        assert!(!text_shape(&"x".repeat(513)));
        assert!(!text_shape(&format!("{}\n", "文".repeat(200)).repeat(40)));
        assert!(!text_shape(""));
    }
}
