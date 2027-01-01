//! A single complete JPEG XL image. Feed only the codestream to jxl-oxide.
//! Compressed auxiliary boxes and linked metadata never reach the decoder.
use super::{CancelToken, Error, Pixels, Purpose, Reservation, buffer};
use jxl_bitstream::Bitstream;
use jxl_oxide::{
    AllocTracker, EnumColourEncoding, ImageHeader, InitializeResult, JxlImage, JxlThreadPool,
    RenderingIntent,
};
use jxl_oxide_common::Bundle;
use std::borrow::Cow;

pub(super) const MAX_INPUT: usize = 8 << 20;
const HEADER_LIMIT: usize = 128 << 10;
const MAX_FRAMES: usize = 8;
const SIGNATURE: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n";
const FILE_TYPE: &[u8] = b"\0\0\0\x14ftypjxl \0\0\0\0jxl ";

pub(super) fn signature(data: &[u8]) -> bool {
    data.starts_with(b"\xff\x0a") || data.starts_with(SIGNATURE)
}

fn codestream(input: &[u8]) -> Option<Cow<'_, [u8]>> {
    if input.starts_with(b"\xff\x0a") {
        return Some(Cow::Borrowed(input));
    }
    let mut boxes = input.strip_prefix(SIGNATURE)?.strip_prefix(FILE_TYPE)?;
    let mut stream: Cow<'_, [u8]> = Cow::Borrowed(&[]);
    let mut next = 0;
    let mut complete = false;
    for _ in 0..512 {
        if boxes.is_empty() {
            break;
        }
        let head = boxes.first_chunk::<8>()?;
        let (len, offset) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
            0 => (boxes.len(), 8),
            1 => (
                usize::try_from(u64::from_be_bytes(boxes.get(8..16)?.try_into().ok()?)).ok()?,
                16,
            ),
            n => (n as usize, 8),
        };
        let body = boxes.get(offset..len)?;
        match &head[4..] {
            b"jxlc" if !complete && next == 0 => {
                stream = Cow::Borrowed(body);
                complete = true;
            }
            b"jxlp" if !complete => {
                let index = u32::from_be_bytes(*body.first_chunk()?);
                if index & 0x7fff_ffff != next {
                    return None;
                }
                next += 1;
                complete = index >> 31 != 0;
                let fragments = stream.to_mut();
                fragments.try_reserve(body.len() - 4).ok()?;
                fragments.extend_from_slice(&body[4..]);
            }
            b"jxlp" | b"jxlc" | b"JXL " | b"ftyp" => return None,
            _ => {}
        }
        boxes = &boxes[len..];
    }
    (complete && boxes.is_empty() && stream.starts_with(b"\xff\x0a")).then_some(stream)
}

fn dimensions(w: u32, h: u32) -> Result<usize, Error> {
    if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || w * h > 8 << 20 {
        return Err(Error::ImageLimit);
    }
    Ok(w as usize * h as usize)
}

fn load(bits: &[u8], budget: usize, stop: &CancelToken) -> Result<JxlImage, Error> {
    let mut pending = JxlImage::builder()
        .pool(JxlThreadPool::none())
        .alloc_tracker(AllocTracker::with_limit(budget))
        .build_uninit();
    let mut chunks = bits.chunks(4096);
    let mut header_bytes = 0;
    let mut image = loop {
        let part = chunks.next().ok_or(Error::Open)?;
        header_bytes += part.len();
        if header_bytes > HEADER_LIMIT {
            return Err(Error::ImageLimit);
        }
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        if pending.feed_bytes(part).map_err(|_| Error::Open)? != part.len() {
            return Err(Error::Open);
        }
        match pending.try_init().map_err(|_| Error::Open)? {
            InitializeResult::NeedMoreData(more) => pending = more,
            InitializeResult::Initialized(image) => break image,
        }
    };
    for part in chunks {
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        if image.num_loaded_frames() > MAX_FRAMES {
            return Err(Error::ImageLimit);
        }
        if image.feed_bytes(part).map_err(|_| Error::Open)? != part.len() {
            return Err(Error::Open);
        }
    }
    image.finalize().map_err(|_| Error::Open)?;
    // Progressive rendering can return an apparently complete frame before
    // EOF. Never promote a short read or an animation to a complete still.
    if !image.is_loading_done() || image.num_loaded_keyframes() != 1 {
        return Err(Error::Open);
    }
    if image.num_loaded_frames() > MAX_FRAMES {
        return Err(Error::ImageLimit);
    }
    for idx in 0..image.num_loaded_frames() {
        let frame = image.frame(idx).ok_or(Error::Open)?.header();
        dimensions(frame.width, frame.height)?;
    }
    Ok(image)
}

pub(super) fn decode(data: &[u8], purpose: Purpose, stop: &CancelToken) -> Result<Pixels, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    if data.len() > MAX_INPUT {
        return Err(Error::ImageLimit);
    }
    // Account for the snapshot, fragments, decoder copies and header work.
    let input_bytes = 5 * data.len() + (2 << 20);
    let _input = Reservation::new(input_bytes, purpose)?;
    let bits = codestream(data).ok_or(Error::ImageUnsupported)?;
    let header = ImageHeader::parse(
        &mut Bitstream::new(&bits[..bits.len().min(HEADER_LIMIT)]),
        (),
    )
    .map_err(|_| Error::ImageUnsupported)?;
    let count = dimensions(header.size.width, header.size.height)?;
    let metadata = &header.metadata;
    if let Some(preview) = &metadata.preview {
        dimensions(preview.width, preview.height)?;
    }
    // The embedded ICC reader allocates outside the tracked grids. Check
    // before initializing the decoder. The desktop expects straight alpha.
    if metadata.colour_encoding.want_icc()
        || metadata.animation.is_some()
        || metadata.ec_info.len() > 1
        || metadata
            .ec_info
            .iter()
            .any(|e| e.alpha_associated() != Some(false))
    {
        return Err(Error::ImageUnsupported);
    }
    let size = (
        header.width_with_orientation(),
        header.height_with_orientation(),
    );
    let budget = (count * 32)
        .clamp(8 << 20, 128 << 20)
        .min(super::SINGLE_WORKSPACE - input_bytes - count * 4);
    let _surfaces = Reservation::new(budget + count * 4, purpose)?;
    let mut image = load(&bits, budget, stop)?;
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let frame = image.render_frame(0).map_err(|_| Error::Open)?;
    let mut stream = frame.stream();
    let channels = stream.channels() as usize;
    if (stream.width(), stream.height()) != size || !matches!(channels, 3 | 4) {
        return Err(Error::ImageUnsupported);
    }
    let mut raw = buffer(count * channels)?;
    for row in raw.chunks_exact_mut(size.0 as usize * channels) {
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        if stream.write_to_buffer(row) != row.len() {
            return Err(Error::Open);
        }
    }
    if stream.write_to_buffer(&mut [0u8; 4]) != 0 {
        return Err(Error::Open);
    }
    // stream() already applied the codestream's orientation.
    Ok(Pixels {
        size,
        orientation: 1,
        raw,
        reduced_from: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: &[u8] = include_bytes!("../../../../../tests/fixtures/preview/plain.jxl");

    fn fragment(index: u32, data: &[u8]) -> Vec<u8> {
        let len = u32::try_from(12 + data.len()).unwrap();
        [&len.to_be_bytes()[..], b"jxlp", &index.to_be_bytes(), data].concat()
    }

    #[test]
    fn fragments_must_be_contiguous_complete_and_unambiguous() {
        let prefix = [SIGNATURE, FILE_TYPE, &fragment(0, &IMAGE[..10])].concat();
        let last = fragment(0x8000_0001, &IMAGE[10..]);
        // An invalid compressed metadata payload must never be decompressed.
        let auxiliary = b"\0\0\0\x10brobExif\xff\xff\xff\xff";
        let valid = [&prefix[..], auxiliary, &last].concat();
        assert_eq!(codestream(&valid).as_deref(), Some(IMAGE));
        assert_eq!(
            decode(&valid, Purpose::Viewer, &CancelToken::new())
                .unwrap()
                .size,
            (192, 128)
        );
        for bad in [
            prefix,
            valid[..valid.len() - 1].to_vec(),
            [&valid[..], &last].concat(),
            [SIGNATURE, FILE_TYPE, &last].concat(),
            [SIGNATURE, FILE_TYPE, b"\0\0\0\x01jxlc", &[255; 8]].concat(),
        ] {
            assert!(codestream(&bad).is_none());
        }
    }

    #[test]
    fn cancellation_and_truncated_progressive_input_never_publish_a_preview() {
        let stop = CancelToken::new();
        for len in [0, 1, 5, IMAGE.len() / 2, IMAGE.len() - 1] {
            assert!(decode(&IMAGE[..len], Purpose::Tile, &stop).is_err());
        }
        stop.cancel();
        assert!(matches!(
            decode(IMAGE, Purpose::Tile, &stop),
            Err(Error::Closed)
        ));
        assert_eq!(dimensions(8192, 1024), Ok(8 << 20));
        for (w, h) in [(8193, 1), (4096, 4096), (u32::MAX, u32::MAX)] {
            assert_eq!(dimensions(w, h), Err(Error::ImageLimit));
        }
    }
}
