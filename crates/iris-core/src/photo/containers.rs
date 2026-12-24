//! Image container header parsers (JPEG, GIF, BMP, PNG, WebP, HEIF/AVIF, TIFF) with
//! magic-byte-first format sniffing.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use super::exif::{self, ExifSummary};
use super::icc::{be16, be32};
use super::{BmpLayout, Mirror};

pub(super) const MAX_ICC: usize = 4 << 20;
pub(super) const MAX_EXIF: usize = 1 << 20;
const MAX_CHUNKS: usize = 4096;
const MAX_JPEG_FILL_BYTES: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeGoal {
    Full,
    OrientationOnly,
    CaptureTimeOnly,
}

impl ProbeGoal {
    #[inline]
    pub(super) fn exif_mode(self) -> exif::Mode {
        match self {
            Self::Full => exif::Mode::Summary,
            Self::OrientationOnly => exif::Mode::Orientation,
            Self::CaptureTimeOnly => exif::Mode::CaptureTime,
        }
    }

    #[inline]
    pub(super) fn exif_only(self) -> bool {
        !matches!(self, Self::Full)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PhotoFormat {
    Jpeg,
    Gif,
    Bmp,
    Png,
    Webp,
    Heif,
    Tiff,
}

pub(super) fn detect_photo_format(magic: &[u8], hint: Option<&str>) -> Option<PhotoFormat> {
    if magic.starts_with(&[0xFF, 0xD8]) {
        return Some(PhotoFormat::Jpeg);
    }
    if matches!(magic.get(..6), Some(b"GIF87a" | b"GIF89a")) {
        return Some(PhotoFormat::Gif);
    }
    if magic.starts_with(b"BM") {
        return Some(PhotoFormat::Bmp);
    }
    if magic.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        return Some(PhotoFormat::Png);
    }
    if magic.len() >= 12 && &magic[..4] == b"RIFF" && &magic[8..12] == b"WEBP" {
        return Some(PhotoFormat::Webp);
    }
    if matches!(
        magic.get(..4),
        Some(b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+")
    ) {
        return Some(PhotoFormat::Tiff);
    }
    if magic.len() >= 12
        && &magic[4..8] == b"ftyp"
        && matches!(
            magic.get(8..12),
            Some(
                b"heic"
                    | b"heix"
                    | b"hevc"
                    | b"hevx"
                    | b"heim"
                    | b"heis"
                    | b"hevm"
                    | b"hevs"
                    | b"mif1"
                    | b"msf1"
                    | b"avif"
                    | b"avis"
            )
        )
    {
        return Some(PhotoFormat::Heif);
    }
    let t = hint?.trim().split(['?', '#']).next()?;
    let ext = Path::new(t)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_else(|| t.trim_start_matches('.'));
    if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        Some(PhotoFormat::Jpeg)
    } else if ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("apng") {
        Some(PhotoFormat::Png)
    } else if ext.eq_ignore_ascii_case("webp") {
        Some(PhotoFormat::Webp)
    } else if ext.eq_ignore_ascii_case("heic")
        || ext.eq_ignore_ascii_case("heif")
        || ext.eq_ignore_ascii_case("avif")
    {
        Some(PhotoFormat::Heif)
    } else if ext.eq_ignore_ascii_case("tif") || ext.eq_ignore_ascii_case("tiff") {
        Some(PhotoFormat::Tiff)
    } else {
        None
    }
}

#[derive(Default)]
pub(super) struct Header {
    pub colour: Option<ColourTag>,
    pub size: Option<(u32, u32)>,
    pub mirror: Option<Mirror>,
    pub rotate_cw: u16,
    pub exif_orientation: Option<u16>,
    /// The JPEG reader stopped just after the first main-image SOS marker.
    pub jpeg_scan: bool,
    pub animation_candidate: bool,
    pub bmp: Option<BmpLayout>,
    pub primary_tiff: bool,
    pub primary_av1: bool,
    pub exif: Option<ExifSummary>,
    pub capture_time: Option<exif::CaptureTime>,
}

pub(super) enum ColourTag {
    Icc(Vec<u8>),
    Nclx { primaries: u16, transfer: u16 },
}

fn read_exact_array<const N: usize, R: Read>(r: &mut R) -> Option<[u8; N]> {
    let mut buf = [0u8; N];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_n<R: Read>(r: &mut R, n: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0; n];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Unified JPEG header reader (`exif_only` goals exit immediately after APP1 EXIF).
pub(super) fn jpeg<R: Read + Seek>(r: &mut R, h: &mut Header, goal: ProbeGoal) -> Option<()> {
    if read_exact_array::<2, _>(r)? != [0xFF, 0xD8] {
        return None;
    }
    let full = goal == ProbeGoal::Full;
    let mut chunks: Vec<Option<Vec<u8>>> = Vec::new();
    let (mut total, mut received, mut invalid_icc, mut saw_exif) = (0, 0, false, false);
    let mut fill_budget = MAX_JPEG_FILL_BYTES;
    for _ in 0..MAX_CHUNKS {
        let mut m = [0u8; 2];
        if r.read_exact(&mut m).is_err() || m[0] != 0xFF {
            break;
        }
        while m[1] == 0xFF {
            if fill_budget == 0 || r.read_exact(&mut m[1..]).is_err() {
                return None;
            }
            fill_budget -= 1;
        }
        let marker = m[1];
        match marker {
            0xD8 | 0x01 | 0xD0..=0xD7 => continue,
            0x00 => break,
            0xDA => {
                h.jpeg_scan = true;
                break;
            }
            0xD9 => break,
            _ => {}
        }
        let len = be16(&read_exact_array::<2, _>(r)?) as usize;
        if len < 2 {
            break;
        }
        let body = len - 2;
        if full
            && matches!(marker, 0xC0..=0xCF)
            && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
            && body >= 5
        {
            let mut seg = [0; 5];
            r.read_exact(&mut seg).ok()?;
            h.size = Some((be16(&seg[3..]) as u32, be16(&seg[1..]) as u32));
            r.seek(SeekFrom::Current((body - 5) as i64)).ok()?;
        } else if marker == 0xE1 && (15..=262_144).contains(&body) && !saw_exif {
            let tag = read_exact_array::<6, _>(r)?;
            let rest = body - 6;
            if &tag == b"Exif\0\0" {
                saw_exif = true;
                let tiff = read_n(r, rest)?;
                exif::tiff(&mut std::io::Cursor::new(&tiff), h, goal.exif_mode());
                if goal.exif_only() {
                    return Some(());
                }
            } else {
                r.seek(SeekFrom::Current(rest as i64)).ok()?;
            }
        } else if full && marker == 0xE2 && body > 14 && h.colour.is_none() && !invalid_icc {
            let mut tag = [0; 14];
            r.read_exact(&mut tag).ok()?;
            let len = body - tag.len();
            if &tag[..12] != b"ICC_PROFILE\0" {
                r.seek(SeekFrom::Current(len as i64)).ok()?;
                continue;
            }
            let (seq, count) = (usize::from(tag[12]), usize::from(tag[13]));
            if chunks.is_empty() {
                chunks.resize_with(count, || None);
            }
            if seq == 0
                || seq > count
                || count != chunks.len()
                || chunks[seq - 1].is_some()
                || len > MAX_ICC - total
            {
                invalid_icc = true;
                chunks.clear();
                r.seek(SeekFrom::Current(len as i64)).ok()?;
                continue;
            }
            let segment = read_n(r, len)?;
            if count == 1 {
                h.colour = Some(ColourTag::Icc(segment));
                continue;
            }
            chunks[seq - 1] = Some(segment);
            total += len;
            received += 1;
            if received == count {
                let mut profile = Vec::with_capacity(total);
                for part in chunks.drain(..).flatten() {
                    profile.extend_from_slice(&part);
                }
                h.colour = Some(ColourTag::Icc(profile));
            }
        } else {
            r.seek(SeekFrom::Current(body as i64)).ok()?;
        }
    }
    Some(())
}

/// Read only the file and DIB headers. Negative height specifies scanline
/// storage order, which the decoder handles, not a display transform.
pub(super) fn bmp<R: Read>(r: &mut R, h: &mut Header) -> Option<()> {
    let file = read_exact_array::<14, _>(r)?;
    let offset = u32::from_le_bytes(file[10..14].try_into().ok()?);
    let len = u32::from_le_bytes(read_exact_array(r)?);
    if &file[..2] != b"BM"
        || !matches!(len, 12 | 40 | 52 | 56 | 64 | 108 | 124)
        || offset < 14 + len
    {
        return None;
    }
    let mut dib = [0_u8; 124];
    r.read_exact(&mut dib[4..len as usize]).ok()?;
    let (width, height, planes) = if len == 12 {
        let w = u16::from_le_bytes([dib[4], dib[5]]);
        let h = u16::from_le_bytes([dib[6], dib[7]]);
        (u32::from(w), u32::from(h), 8)
    } else {
        let w = i32::from_le_bytes(dib[4..8].try_into().ok()?);
        let h = i32::from_le_bytes(dib[8..12].try_into().ok()?);
        (u32::try_from(w).ok()?, h.checked_abs()? as u32, 12)
    };
    if width == 0 || height == 0 || dib[planes..planes + 2] != [1, 0] {
        return None;
    }
    // Extended DIBs may have colour spaces, profiles or channel masks.
    h.bmp = Some(
        match (len, &dib[16..20], u16::from_le_bytes([dib[14], dib[15]])) {
            (40, [0, 0, 0, 0], 1 | 4 | 8 | 16 | 24) => BmpLayout::Opaque,
            (40, [0, 0, 0, 0], 32) => BmpLayout::Bgra {
                offset,
                bottom_up: dib[11] & 0x80 == 0,
            },
            _ => BmpLayout::Other,
        },
    );
    h.size = Some((width, height));
    Some(())
}

pub(super) fn gif<R: Read>(r: &mut R, h: &mut Header) -> Option<()> {
    let bytes = read_exact_array::<10, _>(r)?;
    let w = u16::from_le_bytes([bytes[6], bytes[7]]);
    let hgt = u16::from_le_bytes([bytes[8], bytes[9]]);
    if w > 0 && hgt > 0 {
        h.size = Some((w.into(), hgt.into()));
        // GIF has no frame count in its header. Only the decoder can
        // distinguish a single frame from a sequence.
        h.animation_candidate = true;
    }
    Some(())
}

pub(super) fn png<R: Read + Seek>(r: &mut R, h: &mut Header, goal: ProbeGoal) -> Option<()> {
    if &read_exact_array::<8, _>(r)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let full = goal == ProbeGoal::Full;
    let mut saw_exif = false;
    let mut saw_icc = false;
    for _ in 0..MAX_CHUNKS {
        let head = read_exact_array::<8, _>(r)?;
        let len_u32 = be32(&head);
        let len = len_u32 as usize;
        match &head[4..8] {
            b"IHDR" if full && (8..=64).contains(&len) => {
                let d = read_exact_array::<8, _>(r)?;
                h.size = Some((be32(&d), be32(&d[4..])));
                r.seek(SeekFrom::Current((len - 8 + 4) as i64)).ok()?;
            }
            b"acTL" if full && len == 8 => {
                h.animation_candidate = be32(&read_exact_array::<8, _>(r)?) > 1;
                r.seek(SeekFrom::Current(4)).ok()?;
            }
            b"iCCP" if full && !saw_icc => {
                // PNG permits a single profile. A failed decode must not give
                // every duplicate chunk a fresh decompression budget.
                saw_icc = true;
                if len > MAX_ICC {
                    r.seek(SeekFrom::Current(i64::from(len_u32) + 4)).ok()?;
                    continue;
                }
                let data = read_n(r, len)?;
                r.seek(SeekFrom::Current(4)).ok()?;
                if let Some(name_end) = data.iter().position(|&b| b == 0)
                    && let Some(z) = data.get(name_end + 2..)
                    && let Ok(icc) =
                        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(z, MAX_ICC)
                {
                    h.colour = Some(ColourTag::Icc(icc));
                }
            }
            b"eXIf" if (8..=MAX_EXIF).contains(&len) && !saw_exif => {
                saw_exif = true;
                let data = read_n(r, len)?;
                r.seek(SeekFrom::Current(4)).ok()?;
                let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(&data);
                exif::tiff(&mut std::io::Cursor::new(tiff), h, goal.exif_mode());
                if goal.exif_only() {
                    return Some(());
                }
            }
            b"IDAT" | b"IEND" => return Some(()),
            _ => {
                r.seek(SeekFrom::Current(i64::from(len_u32) + 4)).ok()?;
            }
        }
    }
    Some(())
}

pub(super) fn webp<R: Read + Seek>(r: &mut R, h: &mut Header, goal: ProbeGoal) -> Option<()> {
    let head = read_exact_array::<12, _>(r)?;
    if &head[..4] != b"RIFF" || &head[8..12] != b"WEBP" {
        return None;
    }
    let full = goal == ProbeGoal::Full;
    let le24 = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], 0]);
    let mut left = u64::from(u32::from_le_bytes(head[4..8].try_into().ok()?)).checked_sub(4)?;
    let mut saw_exif = false;
    for _ in 0..MAX_CHUNKS {
        if left < 8 {
            break;
        }
        let c = read_exact_array::<8, _>(r)?;
        let len = u32::from_le_bytes(c[4..].try_into().ok()?) as usize;
        let padded = len as u64 + (len & 1) as u64;
        left = left.checked_sub(8 + padded)?;
        let mut consumed = 0u64;
        match &c[..4] {
            b"VP8X" if full && len >= 10 => {
                let d = read_exact_array::<10, _>(r)?;
                consumed = 10;
                h.size = Some((le24(&d[4..]) + 1, le24(&d[7..]) + 1));
                h.animation_candidate = d[0] & 2 != 0;
            }
            b"ICCP" if full && len <= MAX_ICC && h.colour.is_none() => {
                h.colour = Some(ColourTag::Icc(read_n(r, len)?));
                consumed = len as u64;
            }
            b"EXIF" if len <= MAX_EXIF && !saw_exif => {
                saw_exif = true;
                let data = read_n(r, len)?;
                consumed = len as u64;
                let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(&data);
                exif::tiff(&mut std::io::Cursor::new(tiff), h, goal.exif_mode());
                if goal.exif_only() {
                    return Some(());
                }
            }
            b"VP8L" if full && h.size.is_none() && len >= 5 => {
                let d = read_exact_array::<5, _>(r)?;
                consumed = 5;
                if d[0] == 0x2F {
                    let bits = u32::from_le_bytes(d[1..].try_into().ok()?);
                    h.size = Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1));
                }
            }
            b"VP8 " if full && h.size.is_none() && len >= 10 => {
                let d = read_exact_array::<10, _>(r)?;
                consumed = 10;
                if d[0] & 1 == 0 && d[3..6] == [0x9D, 0x01, 0x2A] {
                    let le14 = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]) as u32 & 0x3FFF;
                    h.size = Some((le14(&d[6..]), le14(&d[8..])));
                }
            }
            _ => {}
        }
        let skip = padded - consumed;
        if skip > 0 {
            r.seek(SeekFrom::Current(skip as i64)).ok()?;
        }
    }
    Some(())
}

pub(super) fn add_mirror(h: &mut Header, m: Mirror) {
    h.rotate_cw = (360 - h.rotate_cw) % 360;
    h.mirror = match h.mirror {
        None => Some(m),
        Some(prev) if prev == m => None,
        Some(_) => {
            h.rotate_cw = (h.rotate_cw + 180) % 360;
            None
        }
    };
}
