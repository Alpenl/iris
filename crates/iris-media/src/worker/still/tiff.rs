//! Bounded classic TIFF still decoding (IFD0 only) and shared classic-TIFF
//! header endianness helpers used across EXIF, DNG, and TIFF preflight.
use super::{CancelToken, Error, MAX_INPUT, MAX_PIXELS, Pixels, buffer, decoded, pixel_count};
use std::{io::Cursor, path::Path};
use tiff::{
    ColorType, TiffError,
    decoder::{Decoder, DecodingResult, Limits},
    tags::Tag,
};

const DNG_VERSION: Tag = Tag::Unknown(50706);
const MAX_ICC_BYTES: usize = 1024 * 1024;
const MAX_IFD_ENTRIES: usize = 512;

#[derive(Clone, Copy)]
pub(in crate::worker::still) struct TiffHeader {
    little: bool,
    pub(super) cr2: bool,
    pub(in crate::worker::still) first_ifd: usize,
}

impl TiffHeader {
    pub(in crate::worker::still) fn parse(data: &[u8]) -> Option<Self> {
        let little = match data.get(..4)? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let raw_off: [u8; 4] = data.get(4..8)?.try_into().ok()?;
        let first_ifd = if little {
            u32::from_le_bytes(raw_off)
        } else {
            u32::from_be_bytes(raw_off)
        } as usize;
        (first_ifd >= 8).then_some(Self {
            little,
            first_ifd,
            cr2: first_ifd >= 16 && data.get(8..12) == Some(b"CR\x02\0"),
        })
    }

    #[inline]
    pub(in crate::worker::still) fn u16(self, bytes: [u8; 2]) -> u16 {
        if self.little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    }

    #[inline]
    pub(in crate::worker::still) fn u32(self, bytes: [u8; 4]) -> u32 {
        if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    }
}

pub(super) fn accepts(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tif") || ext.eq_ignore_ascii_case("tiff"))
}

pub(super) fn signature(data: &[u8]) -> bool {
    matches!(data.get(..4), Some(b"II*\0" | b"MM\0*"))
}

pub(super) fn is_bigtiff(data: &[u8]) -> bool {
    matches!(data.get(..4), Some(b"II+\0" | b"MM\0+"))
}

// Decoder::new parses IFD0 before with_limits can apply. Bound directory size
// and tag counts upfront so untrusted headers cannot trigger large allocations.
fn validate_ifd0(data: &[u8]) -> Result<(), Error> {
    if !signature(data) {
        return Err(if is_bigtiff(data) {
            Error::ImageUnsupported
        } else {
            Error::Open
        });
    }
    let hdr = TiffHeader::parse(data).ok_or(Error::Open)?;
    // CR2 stores a separate sensor pointer in its header. A broken IFD
    // chain cannot establish that the first directory is a standalone TIFF.
    if hdr.cr2 {
        return Err(Error::ImageUnsupported);
    }
    let bytes = data.get(hdr.first_ifd..).ok_or(Error::Open)?;
    let count = usize::from(hdr.u16(*bytes.first_chunk().ok_or(Error::Open)?));
    if !(1..=MAX_IFD_ENTRIES).contains(&count) {
        return Err(Error::ImageLimit);
    }
    let len = 6 + count * 12;
    let body = bytes
        .get(..len)
        .and_then(|s| s.get(2..len - 4))
        .ok_or(Error::Open)?;
    for entry in body.as_chunks::<12>().0 {
        let tag = hdr.u16([entry[0], entry[1]]);
        let values = hdr.u32([entry[4], entry[5], entry[6], entry[7]]) as usize;
        let max_values = if tag == 34675 { MAX_ICC_BYTES } else { 65_536 };
        if values > max_values {
            return Err(Error::ImageLimit);
        }
    }
    Ok(())
}

fn map_error(error: TiffError) -> Error {
    match error {
        TiffError::LimitsExceeded => Error::ImageLimit,
        TiffError::UnsupportedError(_) => Error::ImageUnsupported,
        _ => Error::Open,
    }
}

fn read_icc(decoder: &mut Decoder<Cursor<&[u8]>>) -> Result<Option<Vec<u8>>, Error> {
    let mut ifd = decoder.image_ifd();
    let Some(entry) = ifd.find_entry(Tag::IccProfile) else {
        return Ok(None);
    };
    let count = usize::try_from(entry.count()).map_err(|_| Error::ImageProfile)?;
    if count == 0 || count > MAX_ICC_BYTES {
        return Err(Error::ImageProfile);
    }
    let mut bytes = vec![0u8; count];
    let read = ifd
        .find_tag_bytes(Tag::IccProfile, &mut bytes, 0)
        .map_err(|_| Error::ImageProfile)?
        .ok_or(Error::ImageProfile)?;
    (read == count)
        .then_some(Some(bytes))
        .ok_or(Error::ImageProfile)
}

pub(super) fn decode(data: &[u8], stop: &CancelToken) -> Result<Option<Pixels>, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    validate_ifd0(data)?;
    let mut limits = Limits::default();
    limits.decoding_buffer_size = MAX_PIXELS * 4;
    limits.intermediate_buffer_size = MAX_INPUT;
    limits.ifd_value_size = MAX_ICC_BYTES;
    let mut decoder = Decoder::new(Cursor::new(data))
        .map_err(map_error)?
        .with_limits(limits);
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    // A renamed RAW or an in-memory upload must not present its reduced
    // IFD0 thumbnail as an ordinary full-resolution TIFF.
    if decoder.find_tag(DNG_VERSION).map_err(map_error)?.is_some()
        || (decoder.more_images() || decoder.image_ifd().find_entry(Tag::SubIfd).is_some())
            && decoder
                .find_tag_unsigned::<u32>(Tag::NewSubfileType)
                .map_err(map_error)?
                .is_some_and(|flags| flags & 1 != 0)
    {
        return Err(Error::ImageUnsupported);
    }
    let size = decoder.dimensions().map_err(map_error)?;
    let pixels = pixel_count(size)?;
    let (channels, bits) = match decoder.colortype().map_err(map_error)? {
        ColorType::Gray(b @ (8 | 16)) => (1usize, b),
        ColorType::GrayA(b @ (8 | 16)) => (2usize, b),
        ColorType::RGB(b @ (8 | 16)) => (3usize, b),
        ColorType::RGBA(b @ (8 | 16)) => (4usize, b),
        _ => return Err(Error::ImageUnsupported),
    };
    let orientation = decoder
        .find_tag_unsigned::<u16>(Tag::Orientation)
        .map_err(map_error)?
        .and_then(|v| u8::try_from(v).ok())
        .filter(|v| (1..=8).contains(v))
        .unwrap_or(1);
    let icc = read_icc(&mut decoder)?;
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    let expected = pixels.checked_mul(channels).ok_or(Error::ImageLimit)?;
    let raw = match (bits, decoder.read_image().map_err(map_error)?) {
        (8, DecodingResult::U8(bytes)) => (bytes.len() == expected)
            .then_some(bytes)
            .ok_or(Error::Open)?,
        (16, DecodingResult::U16(words)) => {
            if words.len() != expected {
                return Err(Error::Open);
            }
            let mut out = buffer(expected)?;
            for (chunk_out, chunk_in) in out.chunks_mut(16_384).zip(words.chunks(16_384)) {
                if stop.is_cancelled() {
                    return Err(Error::Closed);
                }
                for (dst, &src) in chunk_out.iter_mut().zip(chunk_in) {
                    *dst = (src >> 8) as u8;
                }
            }
            out
        }
        _ => return Err(Error::ImageUnsupported),
    };
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    decoded(size, orientation, raw, icc.as_deref(), stop)
}
