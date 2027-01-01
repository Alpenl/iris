//! Validate RIFF WEBP chunks, ANMF frames, and nested VP8/VP8L bitstream
//! dimensions before `image-webp` allocates internal decoder buffers.
use super::{Error, MAX_FRAMES, check, dimensions};
use iris_base::rt::CancelToken;

pub(super) fn u24(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], 0])
}

fn riff_chunks(data: &[u8]) -> Result<&[u8], Error> {
    let (header, rest) = data.split_first_chunk::<12>().ok_or(Error::Open)?;
    let declared = u32::from_le_bytes(header[4..8].try_into().map_err(|_| Error::Open)?);
    if &header[..4] != b"RIFF" || &header[8..12] != b"WEBP" || declared as usize != rest.len() + 4 {
        return Err(Error::Open);
    }
    Ok(rest)
}

fn chunk<'a>(input: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8]), Error> {
    let (header, rest) = input.split_first_chunk::<8>().ok_or(Error::Open)?;
    let length = u32::from_le_bytes(header[4..].try_into().map_err(|_| Error::Open)?) as usize;
    let (bytes, rest) = rest.split_at_checked(length).ok_or(Error::Open)?;
    *input = rest.get(length % 2..).ok_or(Error::Open)?;
    Ok((&header[..4], bytes))
}

fn frame_dimensions(kind: &[u8], data: &[u8]) -> Result<(u32, u32), Error> {
    match (kind, data) {
        (b"VP8 ", [tag0, _, _, 0x9d, 0x01, 0x2a, lo, hi, x, y, ..]) if tag0 & 1 == 0 => {
            let edge = |a, b| u32::from(u16::from_le_bytes([a, b]) & 0x3fff);
            Ok((edge(*lo, *hi), edge(*x, *y)))
        }
        (b"VP8L", [0x2f, a, b, c, d, ..]) => {
            let bits = u32::from_le_bytes([*a, *b, *c, *d]);
            Ok(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        _ => Err(Error::Open),
    }
}

pub(in crate::worker::still) fn validate_still(
    data: &[u8],
    canvas: (u32, u32),
) -> Result<(), Error> {
    let mut rest = riff_chunks(data)?;
    let (mut seen_alph, mut seen_image) = (false, false);
    while !rest.is_empty() {
        let (kind, body) = chunk(&mut rest)?;
        if kind == b"ALPH" {
            if seen_alph || seen_image {
                return Err(Error::Open);
            }
            seen_alph = true;
        } else if matches!(kind, b"VP8 " | b"VP8L") {
            if seen_image || (seen_alph && kind != b"VP8 ") {
                return Err(Error::Open);
            }
            let size = frame_dimensions(kind, body)?;
            super::super::pixel_count(size)?;
            if size != canvas {
                return Err(Error::Open);
            }
            seen_image = true;
        }
    }
    seen_image.then_some(()).ok_or(Error::Open)
}

pub(in crate::worker::still) fn validate(
    data: &[u8],
    canvas: (u32, u32),
    stop: &CancelToken,
) -> Result<u32, Error> {
    let mut rest = riff_chunks(data)?;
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
        let actual = frame_dimensions(image.0, image.1)?;
        dimensions(actual)?;
        if actual != size {
            return Err(Error::Open);
        }
    }
    (count > 0).then_some(count).ok_or(Error::Open)
}
