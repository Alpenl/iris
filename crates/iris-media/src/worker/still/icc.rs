//! Convert straight, encoded photo samples to the sRGB used by the desktop.
//! A frame and its gallery/reference copies use the same transform before
//! EXIF orientation or area reduction. This is not monitor calibration.
use super::{CancelToken, Error, Pixels, buffer, pixel_count};
use moxcms::{ColorProfile, DataColorSpace, Layout, ParsingOptions, ProfileClass};

const PROFILE_LIMIT: usize = 1024 * 1024;
const TAG_LIMIT: usize = 128;

/// The JPEG decoder returns None both for untagged images and for an
/// incomplete APP2 sequence. Never silently show uncorrected samples in
/// the latter case. Skip entire metadata blocks, including EXIF thumbnails,
/// and stop at the first scan instead of searching compressed pixels.
pub(super) fn jpeg_profile<'a>(
    mut data: &[u8],
    assembled: Option<&'a [u8]>,
) -> Result<Option<&'a [u8]>, Error> {
    if assembled.is_some() {
        return Ok(assembled);
    }
    while let [0xff, marker, rest @ ..] = data {
        match marker {
            0x00 | 0xd9 | 0xda => break,
            0xff => data = &data[1..],
            0x01 | 0xd0..=0xd8 => data = rest,
            _ => {
                let Some(length) = rest.first_chunk::<2>() else {
                    break;
                };
                let len = u16::from_be_bytes(*length) as usize;
                let Some(body) = rest.get(2..len) else {
                    break;
                };
                if *marker == 0xe2 && body.starts_with(b"ICC_PROFILE\0") {
                    return Err(Error::ImageProfile);
                }
                data = &rest[len..];
            }
        }
    }
    Ok(None)
}

fn profile(bytes: &[u8]) -> Result<ColorProfile, Error> {
    if bytes.len() > PROFILE_LIMIT {
        return Err(Error::ImageProfile);
    }
    let word = |offset| {
        bytes
            .get(offset..offset + 4)
            .and_then(|field| field.first_chunk::<4>())
            .map(|value| u32::from_be_bytes(*value) as usize)
            .ok_or(Error::ImageProfile)
    };
    let count = word(128)?;
    if word(0)? != bytes.len() || count > TAG_LIMIT || bytes.len() < 132 + 12 * count {
        return Err(Error::ImageProfile);
    }

    // Restrict this local copy to the matrix and tone curves. In particular
    // neither localized text nor lookup grids should allocate from untrusted
    // repeat counts. Never substitute a matrix for a device-to-PCS LUT.
    let mut compact = buffer(bytes.len())?;
    compact.copy_from_slice(bytes);
    let tags = &mut compact[132..132 + 12 * count];
    for tag in tags.as_chunks_mut::<12>().0 {
        match &tag[..4] {
            b"rXYZ" | b"gXYZ" | b"bXYZ" | b"rTRC" | b"gTRC" | b"bTRC" | b"kTRC" | b"wtpt" => {}
            [b'A' | b'D', b'2', b'B', _] => return Err(Error::ImageProfile),
            _ => tag[..4].fill(0),
        }
    }
    let source = ColorProfile::new_from_slice_with_options(
        &compact,
        ParsingOptions {
            max_profile_size: PROFILE_LIMIT + 1,
            max_allowed_clut_size: 0,
            ..Default::default()
        },
    )
    .map_err(|_| Error::ImageProfile)?;
    if source.pcs != DataColorSpace::Xyz
        || !matches!(
            source.profile_class,
            ProfileClass::InputDevice | ProfileClass::DisplayDevice | ProfileClass::ColorSpace
        )
    {
        return Err(Error::ImageProfile);
    }
    Ok(source)
}

pub(super) fn convert(
    pixels: &mut Pixels,
    icc: Option<&[u8]>,
    stop: &CancelToken,
) -> Result<(), Error> {
    let Some(bytes) = icc else { return Ok(()) };
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    let source = profile(bytes)?;
    let count = pixel_count(pixels.size)?;
    let channels = pixels.raw.len() / count;
    let layout = match (channels, source.color_space) {
        (1, DataColorSpace::Gray) => Layout::Gray,
        (2, DataColorSpace::Gray) => Layout::GrayAlpha,
        (3, DataColorSpace::Rgb) => Layout::Rgb,
        (4, DataColorSpace::Rgb) => Layout::Rgba,
        _ => return Err(Error::ImageProfile),
    };
    if count * channels != pixels.raw.len() {
        return Err(Error::Open);
    }
    let transform = source
        .create_transform_8bit(
            layout,
            &ColorProfile::new_srgb(),
            layout,
            Default::default(),
        )
        .map_err(|_| Error::ImageProfile)?;

    // Keep one output row, not a second full-resolution image. A cancelled
    // conversion drops its private pixels without publishing a partial frame.
    let stride = pixels.size.0 as usize * channels;
    let mut row = buffer(stride)?;
    for input in pixels.raw.chunks_exact_mut(stride) {
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        transform
            .transform(input, &mut row)
            .map_err(|_| Error::ImageProfile)?;
        input.copy_from_slice(&row);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_actual_app2_declaration_requires_an_assembled_profile() {
        let app2 = b"\xff\xe2\0\x12ICC_PROFILE\0\x01\x02ab";
        for prefix in [
            &b"\xff\xd8\xff\xfe\0\x16"[..], // nested in a comment
            b"\xff\xd8\xff\xe1\0\x16",      // embedded EXIF thumbnail
            b"\xff\xd8\xff\xda",            // past the first scan header
        ] {
            let input = [prefix, app2].concat();
            assert_eq!(jpeg_profile(&input, None), Ok(None));
        }
        let input = [&b"\xff\xd8\xff"[..], app2].concat();
        assert_eq!(jpeg_profile(&input, None), Err(Error::ImageProfile));
    }

    #[test]
    fn srgb_preserves_each_code_including_fully_transparent_rgb() {
        let mut pixels = Pixels {
            reduced_from: None,
            size: (256, 1),
            orientation: 1,
            raw: (0u8..=255).flat_map(|v| [v, 255 - v, v / 2, v]).collect(),
        };
        let expected = pixels.raw.clone();
        let data = ColorProfile::new_srgb().encode().unwrap();
        convert(&mut pixels, Some(&data), &CancelToken::new()).unwrap();
        assert_eq!(pixels.raw, expected);
    }

    #[test]
    fn grayscale_transfer_keeps_the_original_stride_and_alpha() {
        let mut pixels = Pixels {
            reduced_from: None,
            size: (2, 1),
            orientation: 1,
            raw: vec![128, 17, 64, 219],
        };
        let data = ColorProfile::new_gray_with_gamma(1.).encode().unwrap();
        convert(&mut pixels, Some(&data), &CancelToken::new()).unwrap();
        assert!(
            matches!(pixels.raw.as_slice(), [187..=189, 17, 136..=138, 219]),
            "{:?}",
            pixels.raw
        );
    }

    #[test]
    fn oversized_or_ambiguous_profiles_are_rejected_before_conversion() {
        let mut data = ColorProfile::new_srgb().encode().unwrap();
        assert!(profile(&data).is_ok());
        assert!(profile(&data[..data.len() - 1]).is_err());
        data[132..136].copy_from_slice(b"A2B0");
        assert!(matches!(profile(&data), Err(Error::ImageProfile)));
        data[128..132].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(profile(&data), Err(Error::ImageProfile)));
        assert!(matches!(
            profile(&vec![0; PROFILE_LIMIT + 1]),
            Err(Error::ImageProfile)
        ));
    }

    #[test]
    fn cancellation_precedes_profile_parsing() {
        let mut pixels = Pixels {
            reduced_from: None,
            size: (1, 1),
            orientation: 1,
            raw: vec![1, 2, 3],
        };
        let stop = CancelToken::new();
        stop.cancel();
        assert_eq!(
            convert(&mut pixels, Some(b"bad"), &stop),
            Err(Error::Closed)
        );
        assert_eq!(pixels.raw, [1, 2, 3]);
    }
}
