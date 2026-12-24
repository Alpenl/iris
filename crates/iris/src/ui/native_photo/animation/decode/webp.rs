//! Decode individual ANMF patches with the bundled still WebP decoder.
//! Its animation iterator clears the wrong area after a disposed partial
//! frame followed by a translucent full frame. The shared compositor handles
//! that transition and keeps control over the decoded dimensions.
use super::{BlendOp, Cursor, DisposeOp, Duration, Patch, RgbaImage};
use image::{DynamicImage, ImageDecoder, codecs::webp::WebPDecoder};

fn u24(data: &[u8]) -> u32 {
    u32::from_le_bytes([data[0], data[1], data[2], 0])
}

fn chunk<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<(&'a [u8], &'a [u8])> {
    let head = bytes.get(*pos..*pos + 8)?;
    let n = u32::from_le_bytes(head[4..].try_into().ok()?) as usize;
    let start = *pos + 8;
    *pos = start.checked_add(n)?.checked_add(n & 1)?;
    if *pos > bytes.len() {
        return None;
    }
    Some((&head[..4], bytes.get(start..start + n)?))
}

pub(super) struct Header {
    pub(super) first_frame: usize,
    pub(super) has_icc: bool,
}

pub(super) fn first(data: &[u8], size: (u32, u32)) -> Option<Header> {
    // Reuse the shared bounded RIFF/WebP metadata scanner so unflagged `ICCP`
    // chunks, truncated chunks, and missing padding are handled identically to still WebP.
    let meta = crate::platform::webp_metadata(Cursor::new(data), data.len() as u64)?;
    let mut pos = 12;
    let (tag, ext) = chunk(data, &mut pos)?;
    if tag != b"VP8X"
        || ext.len() != 10
        || ext[0] & 2 == 0
        || (u24(&ext[4..]) + 1, u24(&ext[7..]) + 1) != size
    {
        return None;
    }
    let has_icc = meta.has_icc || (ext[0] & 0x20 != 0);
    // ICC and other metadata may precede ANIM.
    for _ in 0..64 {
        match chunk(data, &mut pos)? {
            (b"ANIM", control) if control.len() == 6 => {
                return Some(Header {
                    first_frame: next_position(data, pos)?,
                    has_icc,
                });
            }
            (b"ANIM" | b"ANMF" | b"VP8 " | b"VP8L", _) => return None,
            _ => {}
        }
    }
    None
}

fn next_position(data: &[u8], mut pos: usize) -> Option<usize> {
    for _ in 0..64 {
        if pos == data.len() {
            return Some(pos);
        }
        let start = pos;
        match chunk(data, &mut pos)?.0 {
            b"ANMF" => return Some(start),
            b"ANIM" | b"VP8X" | b"VP8 " | b"VP8L" => return None,
            _ => {}
        }
    }
    None
}

pub(super) fn next(data: &[u8], pos: &mut usize, (w, h): (u32, u32)) -> Option<Patch> {
    let (tag, frame) = chunk(data, pos)?;
    if tag != b"ANMF" || !(28..=(8 << 20)).contains(&frame.len()) {
        return None;
    }
    let (x, y) = (2 * u24(frame), 2 * u24(&frame[3..]));
    let (width, height) = (u24(&frame[6..]) + 1, u24(&frame[9..]) + 1);
    if x + width > w || y + height > h || frame[15] > 3 {
        return None;
    }
    *pos = next_position(data, *pos)?;
    Some(Patch {
        x,
        y,
        pixels: decode(&frame[16..], (width, height))?,
        blend: if frame[15] & 2 == 0 {
            BlendOp::Over
        } else {
            BlendOp::Source
        },
        dispose: if frame[15] & 1 == 0 {
            DisposeOp::None
        } else {
            DisposeOp::Background
        },
        hold: Duration::from_millis(u64::from(u24(&frame[12..]))),
        last: *pos == data.len(),
    })
}

/// A frame contains a VP8L or VP8 chunk, optionally ALPH before VP8. Check
/// its own dimensions *before* invoking the codec, not just the outer ANMF.
fn decode(payload: &[u8], size: (u32, u32)) -> Option<RgbaImage> {
    let mut pos = 0;
    let mut image = chunk(payload, &mut pos)?;
    let alpha = image.0 == b"ALPH";
    if alpha {
        image = chunk(payload, &mut pos)?;
    }
    let inner = match image {
        (b"VP8L", [0x2f, rest @ ..]) if !alpha => {
            let d = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
            (1 + (d & 0x3fff), 1 + ((d >> 14) & 0x3fff))
        }
        (b"VP8 ", d) if d.len() >= 10 && d[3..6] == [0x9d, 1, 0x2a] => {
            let bits = u32::from_le_bytes(d[6..10].try_into().ok()?);
            (bits & 0x3fff, (bits >> 16) & 0x3fff)
        }
        _ => return None,
    };
    if inner != size || pos != payload.len() {
        return None;
    }
    let mut bytes = Vec::with_capacity(30 + payload.len());
    bytes.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    if alpha {
        bytes.extend_from_slice(b"VP8X\x0a\0\0\0\x10\0\0\0");
        bytes.extend_from_slice(&(size.0 - 1).to_le_bytes()[..3]);
        bytes.extend_from_slice(&(size.1 - 1).to_le_bytes()[..3]);
    }
    bytes.extend_from_slice(payload);
    let len = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    let decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
    if decoder.dimensions() != size || decoder.has_animation() {
        return None;
    }
    Some(DynamicImage::from_decoder(decoder).ok()?.into_rgba8())
}
