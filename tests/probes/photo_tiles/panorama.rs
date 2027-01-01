//! M3-2k. A bottom-up 24-bit BMP with a one-pixel signal in blue.
//! Green labels the row, red labels the 64-pixel-wide column group.
use std::io::{self, Write};

pub const WIDTH: usize = 16_384;
pub const HEIGHT: usize = 256;

pub fn write_to(mut output: impl Write) -> io::Result<()> {
    let mut header = [0; 54];
    let len = (header.len() + WIDTH * HEIGHT * 3) as u32;
    header[..2].copy_from_slice(b"BM");
    header[2..6].copy_from_slice(&len.to_le_bytes());
    header[10..14].copy_from_slice(&54u32.to_le_bytes());
    header[14..18].copy_from_slice(&40u32.to_le_bytes());
    header[18..22].copy_from_slice(&(WIDTH as u32).to_le_bytes());
    header[22..26].copy_from_slice(&(HEIGHT as u32).to_le_bytes());
    header[26..28].copy_from_slice(&1u16.to_le_bytes());
    header[28..30].copy_from_slice(&24u16.to_le_bytes());
    output.write_all(&header)?;
    let mut row = vec![[0; 3]; WIDTH];
    for y in (0..HEIGHT).rev() {
        for (x, pixel) in row.iter_mut().enumerate() {
            *pixel = [if x % 2 == 0 { 0 } else { 255 }, y as u8, (x / 64) as u8];
        }
        output.write_all(row.as_flattened())?;
    }
    output.flush()
}

// The isolated harness builds this generator separately from its worker.
#[cfg(not(test))]
fn main() -> io::Result<()> {
    write_to(io::stdout().lock())
}
