//! Limited local DNG support. Inspect a classic TIFF with the existing tiff
//! reader and decode only one explicit JPEG strip. Neither the top-level
//! TIFF thumbnail nor the Bayer strip is a substitute for that preview.
use super::{CancelToken, Error, Pixels, jpeg_sized, pixel_count};
use std::{io::Cursor, ops::Range, path::Path};
use tiff::{
    decoder::{Decoder, IfdDecoder, Limits},
    tags::Tag,
};

const MAX_JPEG: usize = 16 * 1024 * 1024;
const MAX_PREVIEW: usize = 12_582_912;
const DNG_VERSION: Tag = Tag::Unknown(50706);
const CFA_REPEAT: Tag = Tag::Unknown(33421);
const CFA_PATTERN: Tag = Tag::Unknown(33422);

struct Strip {
    size: (u32, u32),
    bytes: Range<usize>,
}

struct Preview {
    jpeg: Strip,
    sensor: (u32, u32),
    orientation: u8,
}

pub(super) fn accepts(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dng"))
}

pub(super) fn signature(data: &[u8]) -> bool {
    matches!(data.get(..4), Some(b"II*\0" | b"MM\0*"))
}

// Decoder::new reads IFD0 before with_limits becomes available. Bound
// directory sizes and value counts first. Only chunky strips are eligible.
fn directory(data: &[u8], start: usize) -> Option<Range<usize>> {
    if start < 8 || start >= data.len() {
        return None;
    }
    let short = if data[0] == b'I' {
        u16::from_le_bytes
    } else {
        u16::from_be_bytes
    };
    let long = if data[0] == b'I' {
        u32::from_le_bytes
    } else {
        u32::from_be_bytes
    };
    let bytes = data.get(start..)?;
    let count = usize::from(short(*bytes.first_chunk()?));
    if !(1..=512).contains(&count) {
        return None;
    }
    let len = 6 + count * 12;
    let mut previous = 0;
    for entry in bytes.get(2..len - 4)?.as_chunks::<12>().0 {
        let tag = short([entry[0], entry[1]]);
        let values = long(entry[4..8].try_into().ok()?);
        if tag <= previous || values > 4096 || (322..=325).contains(&tag) {
            return None;
        }
        // PlanarConfiguration, when present, must be one SHORT equal to 1.
        if tag == 284
            && (values != 1 || short([entry[2], entry[3]]) != 3 || short([entry[8], entry[9]]) != 1)
        {
            return None;
        }
        previous = tag;
    }
    bytes.get(..len)?;
    Some(start..start + len)
}

fn strip(ifd: &mut IfdDecoder<'_>, data: &[u8]) -> Option<Strip> {
    use Tag::*;
    let size = (
        ifd.get_tag_u32(ImageWidth).ok()?,
        ifd.get_tag_u32(ImageLength).ok()?,
    );
    let start = ifd.get_tag_u32(StripOffsets).ok()? as usize;
    let len = ifd.get_tag_u32(StripByteCounts).ok()? as usize;
    if start < 8
        || len == 0
        || ifd.get_tag_u32(RowsPerStrip).ok()? < size.1
        || size.0 == 0
        || size.1 == 0
    {
        return None;
    }
    let bytes = start..start.checked_add(len)?;
    data.get(bytes.clone())?;
    Some(Strip { size, bytes })
}

// tiff 0.11 returns inline BYTE arrays as a list of Unsigned values.
// Verify both type and count and read the four bytes without coercion.
fn four_bytes(ifd: &mut IfdDecoder<'_>, tag: Tag) -> Option<[u8; 4]> {
    let entry = ifd.find_entry(tag)?;
    if entry.field_type() != tiff::tags::Type::BYTE || entry.count() != 4 {
        return None;
    }
    let mut value = [0; 4];
    (ifd.find_tag_bytes(tag, &mut value, 0).ok()?? == 4).then_some(value)
}

fn inspect(data: &[u8], stop: &CancelToken) -> Option<Preview> {
    use Tag::*;
    if !signature(data) || stop.is_cancelled() {
        return None;
    }
    let offset = data.get(4..8)?.try_into().ok()?;
    let first = if data[0] == b'I' {
        u32::from_le_bytes(offset)
    } else {
        u32::from_be_bytes(offset)
    };
    let mut entries = vec![directory(data, first as usize)?];
    let mut limits = Limits::default();
    limits.ifd_value_size = 4096;
    limits.decoding_buffer_size = 64 * 1024;
    let mut decoder = Decoder::new(Cursor::new(data)).ok()?.with_limits(limits);
    let mut root = decoder.image_ifd();
    if !matches!(four_bytes(&mut root, DNG_VERSION)?, [1, _, _, _])
        || root.get_tag_u32(NewSubfileType).ok()? != 1
        || !(2..=15).contains(&root.find_entry(SubIfd)?.count())
    {
        return None;
    }
    let orientation = u8::try_from(root.get_tag_u32(Orientation).ok()?).ok()?;
    if !(1..=8).contains(&orientation) {
        return None;
    }
    let thumb = strip(&mut root, data)?;
    let children = root.get_tag(SubIfd).ok()?.into_ifd_vec().ok()?;
    let mut sensor = None;
    let mut preview = None;
    for ptr in children {
        if stop.is_cancelled() {
            return None;
        }
        let range = directory(data, usize::try_from(ptr.0).ok()?)?;
        if entries
            .iter()
            .any(|seen| seen.start < range.end && range.start < seen.end)
        {
            return None;
        }
        entries.push(range);
        let dir = decoder.read_directory(ptr).ok()?;
        let mut ifd = decoder.read_directory_tags(&dir);
        let kind = (
            ifd.get_tag_u32(NewSubfileType).ok()?,
            ifd.get_tag_u32(PhotometricInterpretation).ok()?,
            ifd.get_tag_u32(Compression).ok()?,
            ifd.get_tag_u32(SamplesPerPixel).ok()?,
        );
        match kind {
            (0, 32803, 1, 1) if sensor.is_none() => {
                let raw = strip(&mut ifd, data)?;
                let (w, h) = raw.size;
                if ifd
                    .find_tag_unsigned::<u8>(Orientation)
                    .ok()?
                    .is_some_and(|v| v != orientation)
                    || ifd.get_tag_u32(BitsPerSample).ok()? != 16
                    || ifd.get_tag_u16_vec(CFA_REPEAT).ok()? != [2, 2]
                    || !matches!(
                        four_bytes(&mut ifd, CFA_PATTERN)?,
                        [0, 1, 1, 2] | [2, 1, 1, 0] | [1, 0, 2, 1] | [1, 2, 0, 1]
                    )
                    || u64::from(w).checked_mul(u64::from(h))?.checked_mul(2)?
                        != raw.bytes.len() as u64
                {
                    return None;
                }
                sensor = Some(raw);
            }
            (1, 6 | 2, 7, 3) if preview.is_none() => {
                let jpeg = strip(&mut ifd, data)?;
                let pixels = pixel_count(jpeg.size).ok()?;
                let encoded = data.get(jpeg.bytes.clone())?;
                if jpeg.bytes.len() > MAX_JPEG
                    || ifd.find_entry(IccProfile).is_some()
                    || ifd.find_entry(JPEGTables).is_some()
                    || pixels > MAX_PREVIEW
                    || ifd.get_tag_u16_vec(BitsPerSample).ok()? != [8, 8, 8]
                    || ifd
                        .find_tag_unsigned::<u8>(Orientation)
                        .ok()?
                        .is_some_and(|v| v != orientation)
                    || !encoded.starts_with(b"\xff\xd8\xff")
                    || !encoded.ends_with(b"\xff\xd9")
                {
                    return None;
                }
                preview = Some(jpeg);
            }
            // Unclear which image should be displayed.
            _ => return None,
        }
    }
    let (sensor, jpeg) = (sensor?, preview?);
    if jpeg.size.0 > sensor.size.0 || jpeg.size.1 > sensor.size.1 {
        return None;
    }
    for strip in [&thumb, &sensor, &jpeg] {
        if entries
            .iter()
            .any(|r| r.start < strip.bytes.end && strip.bytes.start < r.end)
        {
            return None;
        }
        entries.push(strip.bytes.clone());
    }
    Some(Preview {
        jpeg,
        sensor: sensor.size,
        orientation,
    })
}

pub(super) struct Embedded {
    pub(super) pixels: Pixels,
    pub(super) sensor: (u32, u32),
}

pub(super) fn tile(data: &[u8], stop: &CancelToken) -> Result<Option<Pixels>, Error> {
    Ok(decode(data, stop)?.map(|image| image.pixels))
}

pub(super) fn decode(data: &[u8], stop: &CancelToken) -> Result<Option<Embedded>, Error> {
    let preview = inspect(data, stop);
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    let Some(Preview {
        jpeg,
        sensor,
        orientation,
    }) = preview
    else {
        return Ok(None);
    };
    let mut pixels = jpeg_sized(&data[jpeg.bytes], stop, Some(jpeg.size))?.ok_or(Error::Open)?;
    if pixels.orientation != 1 && pixels.orientation != orientation {
        return Err(Error::Open);
    }
    pixels.orientation = orientation;
    let sensor = if orientation >= 5 {
        (sensor.1, sensor.0)
    } else {
        sensor
    };
    Ok(Some(Embedded { pixels, sensor }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const IMAGE: &[u8] = include_bytes!("../../../../../tests/fixtures/preview/right.dng");

    // The fixture writer puts a top-level IFD at 8, then Bayer and JPEG IFDs
    // in order. Mutate only private copies of the synthetic input.
    fn field(offset: usize, tag: u16) -> usize {
        let fields = usize::from(u16::from_le_bytes(
            IMAGE[offset..offset + 2].try_into().unwrap(),
        ));
        (0..fields)
            .map(|n| offset + 2 + 12 * n)
            .find(|&at| IMAGE[at..at + 2] == tag.to_le_bytes())
            .unwrap()
    }

    #[test]
    fn stale_or_unrelated_sources_are_not_claimed() {
        assert!(accepts(Path::new("source.DnG")));
        for name in ["still.tif", "video.mjpeg", "raw.nef", "test.jxl"] {
            assert!(!accepts(Path::new(name)));
        }
        let stop = CancelToken::new();
        assert!(inspect(IMAGE, &stop).is_some());
        for input in [
            b"ordinary image".as_slice(),
            &IMAGE[..7],
            &IMAGE[..620],
            &IMAGE[..202290],
        ] {
            assert!(inspect(input, &stop).is_none());
        }
        stop.cancel();
        assert!(matches!(decode(IMAGE, &stop), Err(Error::Closed)));
    }

    #[test]
    fn invalid_ifd_size_or_offsets_cannot_alias_a_different_picture() {
        assert_eq!(directory(IMAGE, 8), Some(8..314));
        assert_eq!(directory(IMAGE, 314), Some(314..620));
        assert_eq!(directory(IMAGE, 620), Some(620..830));
        let mut huge = IMAGE.to_vec();
        huge[8..10].copy_from_slice(&513u16.to_le_bytes());
        assert!(directory(&huge, 8).is_none());
        huge = IMAGE.to_vec();
        let offset = field(8, 330) + 4;
        huge[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(directory(&huge, 8).is_none());
        for (directory, tag, value) in [
            (8, 50706, 0u32), // not DNG
            (8, 274, 9),      // impossible orientation
            (8, 330, u32::MAX),
            (314, 262, 2), // ordinary RGB, not a sensor
            (314, 33422, 0),
            (314, 279, 2048), // insufficient Bayer bytes
            (620, 259, 1),    // not an encoded JPEG
            (620, 273, 5632), // aliases sensor
            (620, 279, u32::MAX),
        ] {
            let mut changed = IMAGE.to_vec();
            let offset = field(directory, tag) + 8;
            changed[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(
                inspect(&changed, &CancelToken::new()).is_none(),
                "IFD {directory} tag {tag}"
            );
        }
        let mut cyclic = IMAGE.to_vec();
        cyclic[5512..5516].copy_from_slice(&8u32.to_le_bytes());
        assert!(inspect(&cyclic, &CancelToken::new()).is_none());
    }

    #[test]
    fn inline_version_and_bayer_fields_require_exactly_four_bytes() {
        for (ifd, tag) in [(8, 50706), (314, 33422)] {
            let position = field(ifd, tag);
            let mut changed = IMAGE.to_vec();
            // UNDEFINED has the same payload size and byte values.
            changed[position + 2..position + 4].copy_from_slice(&7u16.to_le_bytes());
            assert!(inspect(&changed, &CancelToken::new()).is_none());
            changed = IMAGE.to_vec();
            changed[position + 4..position + 8].copy_from_slice(&3u32.to_le_bytes());
            assert!(inspect(&changed, &CancelToken::new()).is_none());
        }
    }

    #[test]
    fn encoded_dimensions_must_match_the_declared_jpeg_before_allocation() {
        let mut changed = IMAGE.to_vec();
        let width = field(620, 256) + 8;
        changed[width..width + 4].copy_from_slice(&193u32.to_le_bytes());
        assert!(matches!(
            decode(&changed, &CancelToken::new()),
            Err(Error::Open)
        ));
    }
}
