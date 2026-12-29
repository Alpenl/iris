//! Validate ANMF and nested bitstream sizes before image-webp decodes a
//! lossy frame. A small canvas must never hide a large VP8 allocation.
use super::{Error, MAX_FRAMES, check, dimensions};
use iris_base::rt::CancelToken;

pub(super) fn u24(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], 0])
}

fn chunk<'a>(input: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8]), Error> {
    let (header, rest) = input.split_first_chunk::<8>().ok_or(Error::Open)?;
    let length = u32::from_le_bytes(header[4..].try_into().map_err(|_| Error::Open)?) as usize;
    let (bytes, rest) = rest.split_at_checked(length).ok_or(Error::Open)?;
    *input = rest.get(length % 2..).ok_or(Error::Open)?;
    Ok((&header[..4], bytes))
}

pub(super) fn validate(data: &[u8], canvas: (u32, u32), stop: &CancelToken) -> Result<u32, Error> {
    let (header, mut rest) = data.split_first_chunk::<12>().ok_or(Error::Open)?;
    let declared = u32::from_le_bytes(header[4..8].try_into().map_err(|_| Error::Open)?);
    if declared as usize != data.len() - 8 {
        return Err(Error::Open);
    }
    let mut count = 0;
    while !rest.is_empty() {
        check(stop)?;
        let (kind, body) = chunk(&mut rest)?;
        if kind != b"ANMF" {
            continue;
        }
        count += 1;
        if count > MAX_FRAMES {
            return Err(Error::ImageLimit);
        }
        let (meta, mut payload) = body.split_first_chunk::<16>().ok_or(Error::Open)?;
        let size = (u24(&meta[6..]) + 1, u24(&meta[9..]) + 1);
        dimensions(size)?;
        if 2 * u24(meta) + size.0 > canvas.0 || 2 * u24(&meta[3..]) + size.1 > canvas.1 {
            return Err(Error::Open);
        }
        let mut image = chunk(&mut payload)?;
        if image.0 == b"ALPH" {
            image = chunk(&mut payload)?;
            if image.0 != b"VP8 " {
                return Err(Error::Open);
            }
        }
        let actual = match image {
            (b"VP8 ", data) => {
                let &[lo, hi, x, y] = data
                    .get(6..10)
                    .and_then(|b| b.first_chunk())
                    .ok_or(Error::Open)?;
                let edge = |a, b| u32::from(u16::from_le_bytes([a, b]) & 0x3fff);
                (edge(lo, hi), edge(x, y))
            }
            (b"VP8L", [0x2f, a, b, c, d, ..]) => {
                let bits = u32::from_le_bytes([*a, *b, *c, *d]);
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            _ => return Err(Error::Open),
        };
        dimensions(actual)?;
        if actual != size {
            return Err(Error::Open);
        }
    }
    if count == 0 {
        return Err(Error::Open);
    }
    Ok(count)
}
