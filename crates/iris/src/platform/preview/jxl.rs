//! Single-image JPEG XL. Feed only codestream bytes to the decoder, so
//! unrelated compressed metadata boxes never reach a decompressor.

use std::borrow::Cow;
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};

use image::RgbaImage;
use jxl_bitstream::Bitstream;
use jxl_oxide::{
    AllocTracker, EnumColourEncoding, ImageHeader, InitializeResult, JxlImage, JxlThreadPool,
    RenderingIntent,
};
use jxl_oxide_common::Bundle;

use super::{PhotoCharge, PreviewInfo};

const MAX_INPUT: u64 = 8 << 20;
const HEADER_LIMIT: usize = 128 << 10;
const MAX_FRAMES: usize = 8;
const SIGNATURE: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ";

fn codestream(input: &[u8]) -> Option<Cow<'_, [u8]>> {
    if input.starts_with(&[0xff, 0x0a]) {
        return Some(Cow::Borrowed(input));
    }
    let mut boxes = input.strip_prefix(SIGNATURE)?;
    let mut stream: Cow<'_, [u8]> = Cow::Borrowed(&[]);
    let mut next = 0;
    let mut done = false;
    for _ in 0..512 {
        if boxes.is_empty() {
            break;
        }
        let head = boxes.get(..8)?;
        let (len, offset) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
            0 => (boxes.len(), 8),
            1 => (
                usize::try_from(u64::from_be_bytes(boxes.get(8..16)?.try_into().ok()?)).ok()?,
                16,
            ),
            n => (n as usize, 8),
        };
        let body = boxes.get(offset..len)?;
        match &head[4..8] {
            b"jxlc" if !done && next == 0 => {
                stream = Cow::Borrowed(body);
                done = true;
            }
            b"jxlp" if !done => {
                let index = u32::from_be_bytes(body.get(..4)?.try_into().ok()?);
                if index & 0x7fff_ffff != next {
                    return None;
                }
                next += 1;
                done = index >> 31 != 0;
                stream.to_mut().extend_from_slice(&body[4..]);
            }
            b"jxlp" | b"jxlc" | b"JXL " | b"ftyp" => return None,
            _ => {}
        }
        boxes = &boxes[len..];
    }
    (done && boxes.is_empty() && stream.starts_with(&[0xff, 0x0a])).then_some(stream)
}

fn valid_size(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w.max(h) <= 8192 && w * h <= 8 << 20
}

fn load(bits: &[u8], budget: usize, cancelled: &AtomicBool) -> Option<JxlImage> {
    let mut pending = JxlImage::builder()
        .pool(JxlThreadPool::none())
        .alloc_tracker(AllocTracker::with_limit(budget))
        .build_uninit();
    let mut chunks = bits.chunks(4096);
    let mut header_bytes = 0;
    let mut image = loop {
        let part = chunks.next()?;
        header_bytes += part.len();
        if header_bytes > HEADER_LIMIT
            || cancelled.load(Ordering::Acquire)
            || pending.feed_bytes(part).ok()? != part.len()
        {
            return None;
        }
        match pending.try_init().ok()? {
            InitializeResult::NeedMoreData(more) => pending = more,
            InitializeResult::Initialized(image) => break image,
        }
    };
    for part in chunks {
        if cancelled.load(Ordering::Acquire)
            || image.num_loaded_frames() > MAX_FRAMES
            || image.feed_bytes(part).ok()? != part.len()
        {
            return None;
        }
    }
    image.finalize().ok()?;
    // jxl-oxide supports progressive rendering and accepts short reads.
    // Do not show incomplete pixels or silently select an animation frame.
    if !image.is_loading_done()
        || image.num_loaded_keyframes() != 1
        || image.num_loaded_frames() > MAX_FRAMES
    {
        return None;
    }
    for idx in 0..image.num_loaded_frames() {
        let frame = image.frame(idx)?.header();
        if !valid_size(frame.width, frame.height) {
            return None;
        }
    }
    Some(image)
}

pub(super) fn decode(file: &mut File, cancelled: &AtomicBool) -> Option<(RgbaImage, PreviewInfo)> {
    let len = file.metadata().ok()?.len();
    if !(2..=MAX_INPUT).contains(&len) {
        return None;
    }
    // Input, reassembled fragments, decoder copies and header workspace.
    let _input = PhotoCharge::workspace(5 * len + (2 << 20))?;
    let mut bytes = vec![0; len as usize];
    super::read_chunks(file, &mut bytes, cancelled)?;
    render(&bytes, cancelled)
}

fn render(bytes: &[u8], cancelled: &AtomicBool) -> Option<(RgbaImage, PreviewInfo)> {
    let bits = codestream(bytes)?;
    let header = ImageHeader::parse(
        &mut Bitstream::new(&bits[..bits.len().min(HEADER_LIMIT)]),
        (),
    )
    .ok()?;
    let metadata = &header.metadata;
    let stored = (header.size.width, header.size.height);
    // Embedded ICC decoding can allocate outside the tracked grids. Reject
    // it before initializing the decoder. Only straight alpha is supported.
    if !valid_size(stored.0, stored.1)
        || metadata.colour_encoding.want_icc()
        || metadata.animation.is_some()
        || metadata.ec_info.len() > 1
        || metadata
            .ec_info
            .iter()
            .any(|e| e.alpha_associated() != Some(false))
        || metadata
            .preview
            .as_ref()
            .is_some_and(|p| !valid_size(p.width, p.height))
    {
        return None;
    }
    let info = PreviewInfo {
        stored,
        orientation: metadata.orientation as u16,
        embedded: false,
    };
    let (w, h) = info.display();
    let pixels = u64::from(w) * u64::from(h);
    let budget = (pixels * 32).clamp(8 << 20, 128 << 20);
    let _memory = PhotoCharge::workspace(budget + 4 * pixels)?;
    let mut image = load(&bits, budget as usize, cancelled)?;
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let frame = image.render_frame(0).ok()?;
    let mut stream = frame.stream();
    let channels = stream.channels() as usize;
    if (stream.width(), stream.height()) != (w, h) || !matches!(channels, 3 | 4) {
        return None;
    }
    // stream() already applies the codestream orientation.
    let mut row = vec![0u8; w as usize * channels];
    let mut rgba = RgbaImage::new(w, h);
    for target in rgba.rows_mut() {
        if cancelled.load(Ordering::Acquire) || stream.write_to_buffer(&mut row) != row.len() {
            return None;
        }
        for (pixel, src) in target.zip(row.chunks_exact(channels)) {
            *pixel = image::Rgba([src[0], src[1], src[2], src.get(3).copied().unwrap_or(255)]);
        }
    }
    (stream.write_to_buffer(&mut row) == 0).then_some((rgba, info))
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
    fn fragmented_container_requires_complete_contiguous_image_boxes() {
        let prefix = [SIGNATURE, &fragment(0, &IMAGE[..10])].concat();
        let last = fragment(0x8000_0001, &IMAGE[10..]);
        let valid = [&prefix[..], &last].concat();
        assert_eq!(codestream(&valid).as_deref(), Some(IMAGE));
        assert!(codestream(&prefix).is_none());
        assert!(codestream(&valid[..valid.len() - 1]).is_none());
        assert!(codestream(&[&valid[..], &last].concat()).is_none());
        assert!(codestream(&[SIGNATURE, &last].concat()).is_none());
        assert!(codestream(&[SIGNATURE, b"\0\0\0\x01jxlc", &[255; 8]].concat()).is_none());
    }

    #[test]
    fn final_byte_is_required_even_when_progressive_pixels_are_available() {
        for len in [0, 1, 5, IMAGE.len() / 2, IMAGE.len() - 1] {
            assert!(render(&IMAGE[..len], &AtomicBool::new(false)).is_none());
        }
        assert!(render(IMAGE, &AtomicBool::new(true)).is_none());
        assert!(!valid_size(8193, 1));
        assert!(!valid_size(4096, 4096));
        assert!(!valid_size(u32::MAX, u32::MAX));
    }
}
