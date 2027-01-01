//! M3-2k test component. Only a bounded BGR rectangle crosses the pipe.
//! No path, encoded file, native handle or executable payload is accepted.
#[path = "../component/admission.rs"]
mod admission;
use std::io::{self, ErrorKind, Read, Write};

fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("test case");
    if !admission::granted(&mode, args)? {
        return Ok(());
    }
    if !matches!(mode.as_str(), "tile" | "wrong-generation" | "extra-byte") {
        return Err(ErrorKind::InvalidInput.into());
    }
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    // Serial, device generation, source width and height, integer zoom.
    let mut request = [0; 17];
    let mut scan = [0; 256 * 3];
    while input.read(&mut request[..1])? == 1 {
        input.read_exact(&mut request[1..])?;
        let w = usize::from(u16::from_le_bytes([request[12], request[13]]));
        let h = usize::from(u16::from_le_bytes([request[14], request[15]]));
        let scale = usize::from(request[16]);
        if !matches!(scale, 1 | 2)
            || !(1..=256).contains(&(w * scale))
            || !(1..=128).contains(&(h * scale))
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        output.write_all(b"R")?;
        output.flush()?;
        let stride = w * scale * 4;
        let mut pixels = vec![0; stride * h * scale];
        for (y, strip) in pixels.chunks_exact_mut(stride * scale).enumerate() {
            let line = &mut scan[..w * 3];
            input.read_exact(line)?;
            if y % 4 == 0 {
                // Acknowledge the first row for cancellation, then grant
                // at most four more rows (3 KiB) before each timed read.
                output.write_all(b"S")?;
                output.flush()?;
            }
            for dest in strip.chunks_exact_mut(stride) {
                for (group, &[b, g, r]) in dest
                    .chunks_exact_mut(4 * scale)
                    .zip(line.as_chunks::<3>().0)
                {
                    for pixel in group.as_chunks_mut::<4>().0 {
                        *pixel = [b, g, r, 255];
                    }
                }
            }
        }
        if mode == "wrong-generation" {
            request[8] ^= 1;
        }
        output.write_all(&request)?;
        output.write_all(&pixels)?;
        if mode == "extra-byte" {
            output.write_all(b"!")?;
        }
        output.flush()?;
        let mut release = [0; 1];
        input.read_exact(&mut release)?;
        if release != *b"A" {
            return Err(ErrorKind::InvalidData.into());
        }
        drop(pixels);
        output.write_all(b"F")?;
        output.flush()?;
    }
    Ok(())
}
