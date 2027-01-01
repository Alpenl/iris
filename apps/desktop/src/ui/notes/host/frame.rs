//! The picture on screen as a JPEG small enough to keep in a note.
use crate::platform::photo_actions::capture::{Content, Format, Snapshot};
use image::{DynamicImage, codecs::jpeg::JpegEncoder};
use iris_base::rt::CancelToken;

const WIDTH: u32 = 1600;
const HEIGHT: u32 = 1000;
const BYTES: usize = 4 * 1024 * 1024;

pub(super) fn jpeg(shot: Snapshot) -> Option<Vec<u8>> {
    let shot = shot
        .prepare(false, Some(Format::Jpeg), None, &CancelToken::new())
        .ok()?;
    let Content::File(bytes) = shot.content else {
        return None;
    };
    if shot.width <= WIDTH && shot.height <= HEIGHT && bytes.len() <= BYTES {
        return Some(bytes);
    }
    shrink(&image::load_from_memory(&bytes).ok()?, BYTES)
}

fn shrink(image: &DynamicImage, limit: usize) -> Option<Vec<u8>> {
    let small;
    let image = if image.width() > WIDTH || image.height() > HEIGHT {
        small = image.thumbnail(WIDTH, HEIGHT);
        &small
    } else {
        image
    };
    let converted;
    let rgb = match image.as_rgb8() {
        Some(rgb) => rgb,
        None => {
            converted = image.to_rgb8();
            &converted
        }
    };
    [88, 72, 50].into_iter().find_map(|quality| {
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, quality)
            .encode_image(rgb)
            .ok()?;
        (bytes.len() <= limit).then_some(bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_frame_keeps_its_shape_within_the_limits() {
        let wide = DynamicImage::new_rgb8(3840, 1600);
        let bytes = shrink(&wide, BYTES).unwrap();
        let small = image::load_from_memory(&bytes).unwrap();
        assert_eq!((small.width(), small.height()), (1600, 667));
        assert!(shrink(&wide, 100).is_none());
    }
}
