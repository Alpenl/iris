//! Private, one-page stream for a verified component. Not an extension API.
//! One fresh channel per job binds both directions to the same opaque request.
pub const MAX_INPUT_BYTES: u64 = 64 << 20;
pub const MAX_CHUNK: usize = 1 << 20;
pub const MAX_PAGES: u32 = 10_000;
pub const MAX_EDGE: u32 = 2048;
pub const READY: [u8; 8] = *b"IRISPDF1";
pub const PASSWORD: u8 = 3;
pub const PAGE_NUMBER: u8 = 4;
pub const SIZE: u8 = 5;

/// Only lengths and page geometry are sent. Payloads follow these fixed words
/// in bounded blocks. The channel must end immediately after the last byte.
pub fn encode<const N: usize>(values: [u32; N]) -> [[u8; 4]; N] {
    values.map(u32::to_le_bytes)
}

pub fn decode<const N: usize>(words: [[u8; 4]; N]) -> [u32; N] {
    words.map(u32::from_le_bytes)
}
