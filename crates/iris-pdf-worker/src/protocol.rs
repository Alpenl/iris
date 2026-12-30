//! Private, one-page wire protocol shared with `apps/desktop/src/platform/pdf/record.rs`.
//! Fixed little-endian 32-bit framing with bounded block transfers and EOF checks.
pub const MAX_INPUT_BYTES: u64 = 64 << 20;
pub const MAX_CHUNK: usize = 1 << 20;
pub const MAX_PAGES: u32 = 10_000;
pub const MAX_EDGE: u32 = 2048;
pub const READY: [u8; 8] = *b"IRISPDF1";
pub const FAILED: u8 = 1;
pub const PASSWORD: u8 = 3;
pub const PAGE_NUMBER: u8 = 4;
pub const SIZE: u8 = 5;

pub struct Frame {
    pub count: u32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub text: Vec<u8>,
}

pub fn encode<const N: usize>(values: [u32; N]) -> [[u8; 4]; N] {
    values.map(u32::to_le_bytes)
}

pub fn decode<const N: usize>(words: [[u8; 4]; N]) -> [u32; N] {
    words.map(u32::from_le_bytes)
}

pub fn scaled_dimensions(w: f64, h: f64) -> Option<(u32, u32)> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 || w > 1e7 || h > 1e7 {
        return None;
    }
    let longest = w.max(h);
    let edge = |v: f64| (v / longest * f64::from(MAX_EDGE)).round().max(1.0) as u32;
    let width = edge(w);
    let height = edge(h);
    if !(1..=MAX_EDGE).contains(&width) || !(1..=MAX_EDGE).contains(&height) {
        return None;
    }
    Some((width, height))
}
