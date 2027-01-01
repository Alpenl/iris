//! M0-6e test fixture only. Convert a fixed 2×2 RGB tile to a binary graymap.
mod admission;
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

fn main() -> io::Result<ExitCode> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("test case");
    if !admission::granted(&mode, args)? {
        return Ok(ExitCode::SUCCESS);
    }
    let mut out = io::stdout().lock();
    let mut rgb = Vec::new();
    if io::stdin().take(13).read_to_end(&mut rgb)? != 12 {
        return Ok(ExitCode::from(2));
    }
    match mode.as_str() {
        "wait" => {
            out.write_all(b"W")?;
            out.flush()?;
            std::thread::sleep(Duration::from_secs(30));
            return Ok(ExitCode::from(3));
        }
        "partial" => {
            out.write_all(b"P5\n")?;
            return Ok(ExitCode::from(17));
        }
        "stall" => {
            out.write_all(b"P5\n")?;
            out.flush()?;
            std::thread::sleep(Duration::from_secs(30));
            return Ok(ExitCode::from(18));
        }
        "flood" => loop {
            out.write_all(&[0; 4096])?;
            out.flush()?;
        },
        "overrun" => out.write_all(&[0; 16])?,
        "short" => out.write_all(b"P5\n")?,
        "malformed" => out.write_all(&[0; 15])?,
        "convert" => {
            out.write_all(b"P5\n2 2\n255\n")?;
            for pixel in rgb.as_chunks::<3>().0 {
                let [r, g, b] = pixel.map(u16::from);
                out.write_all(&[((77 * r + 150 * g + 29 * b) >> 8) as u8])?;
            }
        }
        _ => return Ok(ExitCode::from(4)),
    }
    Ok(ExitCode::SUCCESS)
}
