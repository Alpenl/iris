//! A classic TIFF with an identified camera or DNG version, a distinct
//! sensor plane and one explicit JPEG. Never search MakerNotes, Bayer
//! data or the ordinary TIFF thumbnail for JPEG markers.
use super::{
    CancelToken, Error, MAX_METADATA, Pixels, Purpose, Reservation, jpeg_sized, pixel_count,
    tiff::TiffHeader,
};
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
const JPEG_OFFSET: Tag = Tag::Unknown(513);
const JPEG_LENGTH: Tag = Tag::Unknown(514);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawFormat {
    Dng,
    Cr2,
    Nef,
    Arw,
}

impl RawFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Dng => "DNG",
            Self::Cr2 => "CR2",
            Self::Nef => "NEF",
            Self::Arw => "ARW",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedSensor {
    pub format: RawFormat,
    pub size: (u32, u32),
}

struct Strip {
    size: (u32, u32),
    bytes: Range<usize>,
}

struct Preview {
    jpeg: Strip,
    sensor: (u32, u32),
    orientation: u8,
}

pub(super) fn format(path: &Path) -> Option<RawFormat> {
    let ext = path.extension()?;
    use RawFormat::*;
    [Dng, Cr2, Nef, Arw]
        .into_iter()
        .find(|kind| ext.eq_ignore_ascii_case(kind.label()))
}

fn identified(root: &mut IfdDecoder<'_>, data: &[u8], format: RawFormat) -> Option<()> {
    let cr2 = data.get(8..12) == Some(b"CR\x02\0");
    if (format == RawFormat::Cr2) != cr2 {
        return None;
    }
    let brand = match format {
        RawFormat::Dng => return (four_bytes(root, DNG_VERSION)?[0] == 1).then_some(()),
        RawFormat::Cr2 => "Canon",
        RawFormat::Nef => "Nikon",
        RawFormat::Arw => "Sony",
    };
    if root.find_entry(DNG_VERSION).is_some() {
        return None;
    }
    let make = root.find_entry(Tag::Make)?;
    if make.field_type() != tiff::tags::Type::ASCII || !(5..=128).contains(&make.count()) {
        return None;
    }
    let name = root.get_tag_ascii_string(Tag::Make).ok()?;
    name.split_ascii_whitespace()
        .next()?
        .eq_ignore_ascii_case(brand)
        .then_some(())
}

// Decoder::new reads IFD0 before with_limits becomes available. Bound
// directory sizes and value counts first. Only chunky strips are eligible.
fn directory(
    data: &[u8],
    hdr: TiffHeader,
    start: usize,
    fields: &mut Vec<Range<usize>>,
) -> Option<Range<usize>> {
    if start < 8 {
        return None;
    }
    let bytes = data.get(start..)?;
    let count = usize::from(hdr.u16(*bytes.first_chunk()?));
    if !(1..=512).contains(&count) {
        return None;
    }
    let len = 6 + count * 12;
    let body = bytes.get(..len)?.get(2..len - 4)?;
    let mut previous = 0;
    for entry in body.as_chunks::<12>().0 {
        let tag = hdr.u16([entry[0], entry[1]]);
        let values = hdr.u32([entry[4], entry[5], entry[6], entry[7]]);
        if tag <= previous || !(1..=4096).contains(&values) || (322..=325).contains(&tag) {
            return None;
        }
        let width = match hdr.u16([entry[2], entry[3]]) {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 => 8,
            _ => return None,
        };
        let n = values as usize * width;
        if n > 4 {
            let at = hdr.u32([entry[8], entry[9], entry[10], entry[11]]) as usize;
            let span = at..at.checked_add(n)?;
            if at < 8 || data.get(span.clone()).is_none() {
                return None;
            }
            fields.push(span);
        }
        // PlanarConfiguration, when present, must be one SHORT equal to 1.
        if tag == 284
            && (values != 1
                || hdr.u16([entry[2], entry[3]]) != 3
                || hdr.u16([entry[8], entry[9]]) != 1)
        {
            return None;
        }
        previous = tag;
    }
    Some(start..start + len)
}

fn strip(ifd: &mut IfdDecoder<'_>, data: &[u8], jpeg_interchange: bool) -> Option<Strip> {
    use Tag::*;
    let size = (
        ifd.get_tag_u32(ImageWidth).ok()?,
        ifd.get_tag_u32(ImageLength).ok()?,
    );
    let (offsets, lengths) =
        if ifd.find_entry(JPEG_OFFSET).is_some() || ifd.find_entry(JPEG_LENGTH).is_some() {
            if !jpeg_interchange
                || ifd.find_entry(StripOffsets).is_some()
                || ifd.find_entry(StripByteCounts).is_some()
            {
                return None;
            }
            (JPEG_OFFSET, JPEG_LENGTH)
        } else {
            if ifd.get_tag_u32(RowsPerStrip).ok()? < size.1 {
                return None;
            }
            (StripOffsets, StripByteCounts)
        };
    let start = ifd.get_tag_u32(offsets).ok()? as usize;
    let len = ifd.get_tag_u32(lengths).ok()? as usize;
    if start < 8 || len == 0 || size.0 == 0 || size.1 == 0 {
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

fn inspect(data: &[u8], format: RawFormat, stop: &CancelToken) -> Option<Preview> {
    use Tag::*;
    if stop.is_cancelled() {
        return None;
    }
    let hdr = TiffHeader::parse(data)?;
    let header = if format == RawFormat::Cr2 { 16 } else { 8 };
    if hdr.first_ifd < header {
        return None;
    }
    let mut fields = Vec::new();
    let mut entries = vec![0..header, directory(data, hdr, hdr.first_ifd, &mut fields)?];
    let mut limits = Limits::default();
    limits.ifd_value_size = 4096;
    limits.decoding_buffer_size = 64 * 1024;
    let mut decoder = Decoder::new(Cursor::new(data)).ok()?.with_limits(limits);
    let mut root = decoder.image_ifd();
    identified(&mut root, data, format)?;
    if root.get_tag_u32(NewSubfileType).ok()? != 1 {
        return None;
    }
    let orientation = u8::try_from(root.get_tag_u32(Orientation).ok()?).ok()?;
    if !(1..=8).contains(&orientation) {
        return None;
    }
    let thumb = strip(&mut root, data, false)?;
    let mut children = if let Some(field) = root.find_entry(SubIfd) {
        if !(1..=15).contains(&field.count()) {
            return None;
        }
        root.get_tag(SubIfd).ok()?.into_ifd_vec().ok()?
    } else {
        Vec::new()
    };
    if format == RawFormat::Dng {
        if children.len() < 2 || root.directory().next().is_some() {
            return None;
        }
    } else {
        children.extend(root.directory().next());
    }
    let mut sensor = None;
    let mut preview = None;
    while let Some(ptr) = children.pop() {
        // One header range, up to 16 IFDs including IFD0. A repeated
        // pointer (including the next-IFD link) overlaps an existing range.
        if stop.is_cancelled() || entries.len() + children.len() > 16 {
            return None;
        }
        let range = directory(data, hdr, usize::try_from(ptr.0).ok()?, &mut fields)?;
        if entries
            .iter()
            .any(|seen| seen.start < range.end && range.start < seen.end)
        {
            return None;
        }
        entries.push(range);
        let dir = decoder.read_directory(ptr).ok()?;
        if format == RawFormat::Dng && dir.next().is_some() {
            return None;
        }
        children.extend(dir.next());
        let mut ifd = decoder.read_directory_tags(&dir);
        if ifd.find_entry(SubIfd).is_some()
            || ifd
                .find_tag_unsigned::<u8>(Orientation)
                .ok()?
                .is_some_and(|v| v != orientation)
        {
            return None;
        }
        let kind = (
            ifd.get_tag_u32(NewSubfileType).ok()?,
            ifd.get_tag_u32(PhotometricInterpretation).ok()?,
            ifd.get_tag_u32(Compression).ok()?,
            ifd.get_tag_u32(SamplesPerPixel).ok()?,
        );
        match kind {
            (0, 32803, 1, 1) if sensor.is_none() => {
                let raw = strip(&mut ifd, data, false)?;
                let (w, h) = raw.size;
                if (format == RawFormat::Cr2
                    && ptr.0 != u64::from(hdr.u32(*data.get(12..)?.first_chunk()?)))
                    || w.max(h) > 16_384
                    || u64::from(w) * u64::from(h) > 100_000_000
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
            (1, 6 | 2, compression @ (6 | 7), 3)
                if preview.is_none() && (compression == 7 || format != RawFormat::Dng) =>
            {
                let jpeg = strip(&mut ifd, data, format != RawFormat::Dng)?;
                let pixels = pixel_count(jpeg.size).ok()?;
                let encoded = data.get(jpeg.bytes.clone())?;
                if jpeg.bytes.len() > MAX_JPEG
                    || ifd.find_entry(IccProfile).is_some()
                    || ifd.find_entry(JPEGTables).is_some()
                    || pixels > MAX_PREVIEW
                    || ifd.get_tag_u16_vec(BitsPerSample).ok()? != [8, 8, 8]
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
    // Identical metadata values may share storage, but neither the camera
    // identifier nor a pointer table can be borrowed from image payloads.
    if fields.iter().any(|field| {
        entries
            .iter()
            .any(|r| r.start < field.end && field.start < r.end)
    }) {
        return None;
    }
    entries.extend(fields);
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
    pub(super) sensor: EmbeddedSensor,
}

pub(super) fn decode(
    data: &[u8],
    format: RawFormat,
    purpose: Purpose,
    stop: &CancelToken,
) -> Result<Option<Embedded>, Error> {
    let preview = inspect(data, format, stop);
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
    let _surfaces = Reservation::new(pixel_count(jpeg.size)? * 8 + MAX_METADATA, purpose)?;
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
    if purpose == Purpose::Tile {
        pixels = super::thumbnail::tile_pixels(pixels, stop)?;
    }
    Ok(Some(Embedded {
        pixels,
        sensor: EmbeddedSensor {
            format,
            size: sensor,
        },
    }))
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
        assert_eq!(format(Path::new("source.DnG")), Some(RawFormat::Dng));
        assert_eq!(format(Path::new("raw.nef")), Some(RawFormat::Nef));
        for name in ["still.tif", "video.mjpeg", "test.jxl"] {
            assert!(format(Path::new(name)).is_none());
        }
        let stop = CancelToken::new();
        assert!(inspect(IMAGE, RawFormat::Dng, &stop).is_some());
        for input in [
            b"ordinary image".as_slice(),
            &IMAGE[..7],
            &IMAGE[..620],
            &IMAGE[..202290],
        ] {
            assert!(inspect(input, RawFormat::Dng, &stop).is_none());
        }
        stop.cancel();
        assert!(matches!(
            decode(IMAGE, RawFormat::Dng, Purpose::Viewer, &stop),
            Err(Error::Closed)
        ));
    }

    #[test]
    fn invalid_ifd_size_or_offsets_cannot_alias_a_different_picture() {
        let hdr = TiffHeader::parse(IMAGE).unwrap();
        let check = |bytes: &[u8], pos| directory(bytes, hdr, pos, &mut Vec::new());
        assert_eq!(check(IMAGE, 8), Some(8..314));
        assert_eq!(check(IMAGE, 314), Some(314..620));
        assert_eq!(check(IMAGE, 620), Some(620..830));
        let mut huge = IMAGE.to_vec();
        huge[8..10].copy_from_slice(&513u16.to_le_bytes());
        assert!(check(&huge, 8).is_none());
        huge = IMAGE.to_vec();
        let offset = field(8, 330) + 4;
        huge[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(check(&huge, 8).is_none());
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
                inspect(&changed, RawFormat::Dng, &CancelToken::new()).is_none(),
                "IFD {directory} tag {tag}"
            );
        }
        let mut cyclic = IMAGE.to_vec();
        cyclic[5512..5516].copy_from_slice(&8u32.to_le_bytes());
        assert!(inspect(&cyclic, RawFormat::Dng, &CancelToken::new()).is_none());
    }

    #[test]
    fn inline_version_and_bayer_fields_require_exactly_four_bytes() {
        for (ifd, tag) in [(8, 50706), (314, 33422)] {
            let position = field(ifd, tag);
            let mut changed = IMAGE.to_vec();
            // UNDEFINED has the same payload size and byte values.
            changed[position + 2..position + 4].copy_from_slice(&7u16.to_le_bytes());
            assert!(inspect(&changed, RawFormat::Dng, &CancelToken::new()).is_none());
            changed = IMAGE.to_vec();
            changed[position + 4..position + 8].copy_from_slice(&3u32.to_le_bytes());
            assert!(inspect(&changed, RawFormat::Dng, &CancelToken::new()).is_none());
        }
    }

    #[test]
    fn encoded_dimensions_must_match_the_declared_jpeg_before_allocation() {
        let mut changed = IMAGE.to_vec();
        let width = field(620, 256) + 8;
        changed[width..width + 4].copy_from_slice(&193u32.to_le_bytes());
        assert!(matches!(
            decode(
                &changed,
                RawFormat::Dng,
                Purpose::Viewer,
                &CancelToken::new()
            ),
            Err(Error::Open)
        ));
    }
}
