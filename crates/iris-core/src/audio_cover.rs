//! Bounded, pure-Rust embedded cover-art extractor for local audio containers.
//!
//! Supports ID3v2 (`PIC` / `APIC`, v2.2/v2.3/v2.4, with unsynchronisation & data-length
//! indicators), FLAC (`METADATA_BLOCK_PICTURE`), MP4/M4A/ALAC (`moov/udta/meta/ilst/covr`),
//! OGG Vorbis & Opus (`METADATA_BLOCK_PICTURE` / `COVERART`), WAV (`RIFF` `id3 ` chunk),
//! AIFF (`FORM` `ID3 ` chunk), and WMA/ASF (`WM/Picture`).
//!
//! Every parser enforces strict byte, chunk, page, and recursion caps so malformed or
//! adversarial files never hang, allocate unbounded memory, or trigger remote fetches.

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;

/// Strict upper bound on extracted raw cover image payload bytes (16 MiB).
pub const MAX_AUDIO_COVER_BYTES: usize = 16 * 1024 * 1024;
/// Upper bound on total ID3v2 tag bytes scanned (24 MiB).
const MAX_ID3_TAG_BYTES: u64 = 24 * 1024 * 1024;
/// Maximum number of frames / metadata blocks / container chunks visited per file.
const MAX_CONTAINER_ITEMS: usize = 512;
/// Maximum MP4 box nesting depth (`moov -> udta -> meta -> ilst -> covr -> data`).
const MAX_MP4_DEPTH: usize = 8;
/// Maximum number of Ogg pages scanned for Vorbis/Opus comment headers.
const MAX_OGG_PAGES: usize = 256;
/// Maximum reassembled Ogg comment packet size (24 MiB, allows ~16 MiB base64 cover).
const MAX_OGG_PACKET_BYTES: usize = 24 * 1024 * 1024;
/// Maximum number of Vorbis/Opus user comments scanned.
const MAX_VORBIS_COMMENTS: u32 = 1024;
/// ID3 / FLAC picture type value for Front Cover (preferred over secondary art).
const PIC_TYPE_FRONT_COVER: u32 = 3;

/// Validated embedded cover-art image bytes extracted from an audio container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedCover {
    pub bytes: Vec<u8>,
}

/// Extracts bounded embedded cover art from a local audio file on disk.
///
/// Returns `None` if the file cannot be opened as a regular file, has no embedded cover art,
/// references an external URL (`"-->"`), exceeds size budgets, or carries unrecognized bytes.
pub fn extract_embedded_cover(path: &Path) -> Option<EmbeddedCover> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() < 12 {
        return None;
    }
    let mut reader = BufReader::new(file);
    extract_embedded_cover_from_reader(&mut reader)
}

/// Extracts bounded embedded cover art from any seekable byte stream.
pub fn extract_embedded_cover_from_reader<R: Read + Seek>(r: &mut R) -> Option<EmbeddedCover> {
    let file_len = r.seek(SeekFrom::End(0)).ok()?;
    if file_len < 12 {
        return None;
    }
    r.seek(SeekFrom::Start(0)).ok()?;
    let mut magic = [0u8; 16];
    let n = read_up_to(r, &mut magic)?;
    if n < 12 {
        return None;
    }
    r.seek(SeekFrom::Start(0)).ok()?;

    // 1. ID3v2 header (MP3, AAC, or ID3v2-prepended FLAC).
    if &magic[..3] == b"ID3" {
        let (cover, after_id3) = parse_id3v2_at(r, 0, file_len);
        if let Some(cover) = cover {
            return Some(cover);
        }
        // Some FLAC files carry a leading ID3v2 tag followed by the `fLaC` stream.
        if let Some(next_off) = after_id3
            && next_off + 4 <= file_len
            && r.seek(SeekFrom::Start(next_off)).is_ok()
        {
            let mut sig = [0u8; 4];
            if r.read_exact(&mut sig).is_ok() && &sig == b"fLaC" {
                return parse_flac(r, next_off, file_len);
            }
        }
        return None;
    }

    // 2. Native FLAC stream (`fLaC`).
    if &magic[..4] == b"fLaC" {
        return parse_flac(r, 0, file_len);
    }

    // 3. ISO BMFF / MP4 / M4A / ALAC (`....ftyp`).
    if &magic[4..8] == b"ftyp" {
        return parse_mp4(r, file_len);
    }

    // 4. Ogg container (Vorbis / Opus).
    if &magic[..4] == b"OggS" {
        return parse_ogg(r, file_len);
    }

    // 5. WAV (`RIFF....WAVE`) with embedded `id3 ` chunk.
    if &magic[..4] == b"RIFF" && &magic[8..12] == b"WAVE" {
        return parse_wav_id3(r, file_len);
    }

    // 6. AIFF / AIFC (`FORM....AIFF` or `FORM....AIFC`) with embedded `ID3 ` chunk.
    if &magic[..4] == b"FORM" && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC") {
        return parse_aiff_id3(r, file_len);
    }

    // 7. WMA / ASF (ASF Header Object GUID).
    if n >= 16 && magic == ASF_HEADER_OBJECT_GUID {
        return parse_asf(r, file_len);
    }

    None
}

fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> Option<usize> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(k) => total += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(total)
}

fn read_exact_array<const N: usize, R: Read>(r: &mut R) -> Option<[u8; N]> {
    let mut buf = [0u8; N];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_bounded_vec<R: Read>(r: &mut R, len: usize, max_len: usize) -> Option<Vec<u8>> {
    if len == 0 || len > max_len {
        return None;
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Checks whether `bytes` begins with a recognized raster image signature supported by Iris.
pub fn is_supported_cover_image_magic(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || bytes.len() > MAX_AUDIO_COVER_BYTES {
        return false;
    }
    // JPEG (SOI)
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return true;
    }
    // PNG
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return true;
    }
    // WebP
    if &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return true;
    }
    // GIF
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return true;
    }
    // TIFF (little-endian II*\0 or big-endian MM\0*)
    if bytes.starts_with(&[0x49, 0x49, 0x2A, 0x00]) || bytes.starts_with(&[0x4D, 0x4D, 0x00, 0x2A])
    {
        return true;
    }
    false
}

fn validate_cover(bytes: Vec<u8>) -> Option<EmbeddedCover> {
    is_supported_cover_image_magic(&bytes).then_some(EmbeddedCover { bytes })
}

fn decode_synchsafe_u32(b: [u8; 4]) -> Option<u32> {
    if (b[0] | b[1] | b[2] | b[3]) & 0x80 != 0 {
        return None;
    }
    Some(
        ((u32::from(b[0])) << 21)
            | ((u32::from(b[1])) << 14)
            | ((u32::from(b[2])) << 7)
            | u32::from(b[3]),
    )
}

fn remove_id3_unsync(raw: &[u8], max_out: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len().min(max_out));
    let mut i = 0;
    while i < raw.len() {
        let b = raw[i];
        if out.len() >= max_out {
            return None;
        }
        out.push(b);
        if b == 0xFF && raw.get(i + 1) == Some(&0x00) {
            i += 2;
        } else {
            i += 1;
        }
    }
    Some(out)
}

/// Skips an ID3v2 NUL-terminated string in `data` starting at `offset` for the given encoding
/// (`0` = ISO-8859-1, `1` = UTF-16 with BOM, `2` = UTF-16BE, `3` = UTF-8).
fn skip_id3_text(data: &[u8], offset: usize, encoding: u8) -> Option<usize> {
    if offset >= data.len() {
        return None;
    }
    match encoding {
        0 | 3 => {
            let rel = data[offset..].iter().position(|&b| b == 0)?;
            Some(offset + rel + 1)
        }
        1 | 2 => {
            let mut i = offset;
            while i + 1 < data.len() {
                if data[i] == 0 && data[i + 1] == 0 {
                    return Some(i + 2);
                }
                i += 2;
            }
            None
        }
        _ => None,
    }
}

/// Parses an ID3v2.2 / v2.3 / v2.4 tag starting at `start_off` within `limit_end`.
/// Returns `(Option<EmbeddedCover>, Option<tag_end_offset>)`.
fn parse_id3v2_at<R: Read + Seek>(
    r: &mut R,
    start_off: u64,
    limit_end: u64,
) -> (Option<EmbeddedCover>, Option<u64>) {
    if start_off + 10 > limit_end || r.seek(SeekFrom::Start(start_off)).is_err() {
        return (None, None);
    }
    let Some(header) = read_exact_array::<10, _>(r) else {
        return (None, None);
    };
    if &header[..3] != b"ID3" {
        return (None, None);
    }
    let major = header[3];
    if !matches!(major, 2..=4) || header[4] == 0xFF {
        return (None, None);
    }
    let Some(tag_body_size) = decode_synchsafe_u32([header[6], header[7], header[8], header[9]])
    else {
        return (None, None);
    };
    let tag_end = match start_off.checked_add(10 + u64::from(tag_body_size)) {
        Some(end) if end <= limit_end => end,
        _ => return (None, None),
    };
    if u64::from(tag_body_size) > MAX_ID3_TAG_BYTES {
        return (None, Some(tag_end));
    }

    let flags = header[5];
    let tag_unsync = (flags & 0x80) != 0;
    let has_ext_header = (flags & 0x40) != 0;

    // For ID3v2.2/v2.3 with whole-tag unsynchronisation, decode the tag body in memory once.
    if tag_unsync && major < 4 {
        let Some(raw) = read_bounded_vec(r, tag_body_size as usize, MAX_ID3_TAG_BYTES as usize)
        else {
            return (None, Some(tag_end));
        };
        let Some(clean) = remove_id3_unsync(&raw, MAX_ID3_TAG_BYTES as usize) else {
            return (None, Some(tag_end));
        };
        let mut cursor = Cursor::new(clean.as_slice());
        let cover = parse_id3_frames(
            &mut cursor,
            0,
            clean.len() as u64,
            major,
            has_ext_header,
            false,
        );
        return (cover, Some(tag_end));
    }

    let cover = parse_id3_frames(
        r,
        start_off + 10,
        tag_end,
        major,
        has_ext_header,
        tag_unsync,
    );
    (cover, Some(tag_end))
}

fn parse_id3_frames<R: Read + Seek>(
    r: &mut R,
    mut pos: u64,
    tag_end: u64,
    major: u8,
    has_ext_header: bool,
    tag_unsync: bool,
) -> Option<EmbeddedCover> {
    if r.seek(SeekFrom::Start(pos)).is_err() {
        return None;
    }
    // Skip optional extended header (v2.3 / v2.4).
    if has_ext_header && major >= 3 {
        if pos + 4 > tag_end {
            return None;
        }
        let ext_raw = read_exact_array::<4, _>(r)?;
        let ext_skip = if major == 4 {
            // ID3v2.4 extended header size includes the 4 size bytes (synchsafe).
            let total = u64::from(decode_synchsafe_u32(ext_raw)?);
            if total < 6 {
                return None;
            }
            total
        } else {
            // ID3v2.3 extended header size excludes the 4 size bytes.
            4 + u64::from(u32::from_be_bytes(ext_raw))
        };
        pos = pos.checked_add(ext_skip)?;
        if pos > tag_end || r.seek(SeekFrom::Start(pos)).is_err() {
            return None;
        }
    }

    let mut fallback_cover: Option<EmbeddedCover> = None;

    for _ in 0..MAX_CONTAINER_ITEMS {
        let frame_header_len = if major == 2 { 6u64 } else { 10u64 };
        if pos + frame_header_len > tag_end {
            break;
        }
        if r.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }

        let (is_pic, frame_size, frame_flags) = if major == 2 {
            let fh = read_exact_array::<6, _>(r)?;
            if fh[0] == 0 {
                break; // Padding reached.
            }
            if !fh[..3]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                break;
            }
            let size = ((u32::from(fh[3])) << 16) | ((u32::from(fh[4])) << 8) | u32::from(fh[5]);
            (&fh[..3] == b"PIC", u64::from(size), [0u8, 0u8])
        } else {
            let fh = read_exact_array::<10, _>(r)?;
            if fh[0] == 0 {
                break; // Padding reached.
            }
            if !fh[..4]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                break;
            }
            let raw_size = [fh[4], fh[5], fh[6], fh[7]];
            let size = if major == 4 {
                // Spec uses synchsafe u32, but some encoders write plain big-endian u32.
                if let Some(ss) = decode_synchsafe_u32(raw_size) {
                    let ss_u64 = u64::from(ss);
                    if pos + 10 + ss_u64 <= tag_end {
                        ss_u64
                    } else {
                        u64::from(u32::from_be_bytes(raw_size))
                    }
                } else {
                    u64::from(u32::from_be_bytes(raw_size))
                }
            } else {
                u64::from(u32::from_be_bytes(raw_size))
            };
            (&fh[..4] == b"APIC", size, [fh[8], fh[9]])
        };

        let payload_start = pos + frame_header_len;
        let Some(next_pos) = payload_start.checked_add(frame_size) else {
            break;
        };
        if frame_size == 0 || next_pos > tag_end {
            break;
        }

        if is_pic && frame_size <= (MAX_AUDIO_COVER_BYTES as u64) + 65_536 {
            let compressed_or_encrypted = if major == 4 {
                (frame_flags[1] & 0x0C) != 0
            } else if major == 3 {
                (frame_flags[1] & 0xC0) != 0
            } else {
                false
            };
            if !compressed_or_encrypted
                && let Some(raw) =
                    read_bounded_vec(r, frame_size as usize, MAX_AUDIO_COVER_BYTES + 65_536)
            {
                let frame_unsync = major == 4 && (tag_unsync || (frame_flags[1] & 0x02) != 0);
                let has_data_len = major == 4 && (frame_flags[1] & 0x01) != 0;
                let has_group = if major == 4 {
                    (frame_flags[1] & 0x40) != 0
                } else if major == 3 {
                    (frame_flags[1] & 0x20) != 0
                } else {
                    false
                };
                let mut skip = 0usize;
                if has_group {
                    skip += 1;
                }
                if has_data_len {
                    skip += 4;
                }
                if let Some(body) = raw.get(skip..) {
                    let decoded;
                    let payload = if frame_unsync {
                        let Some(d) = remove_id3_unsync(body, MAX_AUDIO_COVER_BYTES + 65_536)
                        else {
                            pos = next_pos;
                            continue;
                        };
                        decoded = d;
                        decoded.as_slice()
                    } else {
                        body
                    };
                    if let Some((pic_type, cover)) = parse_id3_picture_payload(payload, major == 2)
                    {
                        if pic_type == PIC_TYPE_FRONT_COVER {
                            return Some(cover);
                        }
                        if fallback_cover.is_none() {
                            fallback_cover = Some(cover);
                        }
                    }
                }
            }
        }

        pos = next_pos;
    }

    fallback_cover
}

fn parse_id3_picture_payload(payload: &[u8], is_v22: bool) -> Option<(u32, EmbeddedCover)> {
    if payload.len() < 8 {
        return None;
    }
    let encoding = payload[0];
    let (mime, pic_type_pos) = if is_v22 {
        // ID3v2.2 PIC: [encoding:1][image_format:3][pic_type:1][description\0][data]
        (&payload[1..4], 4usize)
    } else {
        // ID3v2.3/v2.4 APIC: [encoding:1][mime\0][pic_type:1][description\0][data]
        let nul = payload[1..].iter().position(|&b| b == 0)?;
        (&payload[1..1 + nul], 1 + nul + 1)
    };
    // ID3v2 specifies MIME `"-->"` for external image URLs — never fetch remote links.
    if mime == b"-->" {
        return None;
    }
    let pic_type = u32::from(*payload.get(pic_type_pos)?);
    let data_start = skip_id3_text(payload, pic_type_pos + 1, encoding)?;
    let image_slice = payload.get(data_start..)?;
    let cover = validate_cover(image_slice.to_vec())?;
    Some((pic_type, cover))
}

/// Parses a native FLAC stream (`fLaC`) starting at `start_off`.
fn parse_flac<R: Read + Seek>(r: &mut R, start_off: u64, file_len: u64) -> Option<EmbeddedCover> {
    let mut pos = start_off.checked_add(4)?;
    if pos > file_len || r.seek(SeekFrom::Start(pos)).is_err() {
        return None;
    }
    let mut fallback: Option<EmbeddedCover> = None;

    for _ in 0..MAX_CONTAINER_ITEMS {
        if pos + 4 > file_len {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let head = read_exact_array::<4, _>(r)?;
        let is_last = (head[0] & 0x80) != 0;
        let block_type = head[0] & 0x7F;
        let len = ((u32::from(head[1])) << 16) | ((u32::from(head[2])) << 8) | u32::from(head[3]);
        let body_start = pos + 4;
        let next_pos = body_start.checked_add(u64::from(len))?;
        if next_pos > file_len {
            break;
        }

        // Metadata block type 6 = PICTURE.
        if block_type == 6
            && (len as usize) <= MAX_AUDIO_COVER_BYTES + 65_536
            && let Some(raw) = read_bounded_vec(r, len as usize, MAX_AUDIO_COVER_BYTES + 65_536)
            && let Some((pic_type, cover)) = parse_flac_picture_block(&raw)
        {
            if pic_type == PIC_TYPE_FRONT_COVER {
                return Some(cover);
            }
            if fallback.is_none() {
                fallback = Some(cover);
            }
        }

        pos = next_pos;
        if is_last {
            break;
        }
    }

    fallback
}

/// Parses a FLAC `METADATA_BLOCK_PICTURE` payload (shared by FLAC and Ogg Vorbis/Opus).
fn parse_flac_picture_block(block: &[u8]) -> Option<(u32, EmbeddedCover)> {
    let read_u32 = |off: &mut usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let bytes: [u8; 4] = block.get(*off..end)?.try_into().ok()?;
        *off = end;
        Some(u32::from_be_bytes(bytes))
    };

    let mut off = 0usize;
    let pic_type = read_u32(&mut off)?;
    let mime_len = read_u32(&mut off)? as usize;
    let mime_end = off.checked_add(mime_len)?;
    let mime = block.get(off..mime_end)?;
    if mime == b"-->" {
        return None;
    }
    off = mime_end;

    let desc_len = read_u32(&mut off)? as usize;
    off = off.checked_add(desc_len)?;
    // Skip width, height, color depth, indexed color count (4 * u32 = 16 bytes).
    off = off.checked_add(16)?;

    let data_len = read_u32(&mut off)? as usize;
    if data_len == 0 || data_len > MAX_AUDIO_COVER_BYTES {
        return None;
    }
    let data_end = off.checked_add(data_len)?;
    let img = block.get(off..data_end)?;
    let cover = validate_cover(img.to_vec())?;
    Some((pic_type, cover))
}

/// Parses an ISO BMFF / MP4 / M4A / ALAC file for `moov/udta/meta/ilst/covr/data`.
fn parse_mp4<R: Read + Seek>(r: &mut R, file_len: u64) -> Option<EmbeddedCover> {
    let mut visited = 0usize;
    find_mp4_cover_in_range(r, 0, file_len, 0, &mut visited)
}

fn read_mp4_box_header<R: Read + Seek>(
    r: &mut R,
    pos: u64,
    range_end: u64,
) -> Option<([u8; 4], u64, u64)> {
    if pos + 8 > range_end {
        return None;
    }
    r.seek(SeekFrom::Start(pos)).ok()?;
    let head = read_exact_array::<8, _>(r)?;
    let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let box_type = [head[4], head[5], head[6], head[7]];
    let (header_len, total_size) = match size32 {
        0 => (8u64, range_end.checked_sub(pos)?),
        1 => {
            if pos + 16 > range_end {
                return None;
            }
            let ext = read_exact_array::<8, _>(r)?;
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                return None;
            }
            (16u64, size64)
        }
        s if s >= 8 => (8u64, u64::from(s)),
        _ => return None,
    };
    let box_end = pos.checked_add(total_size)?;
    if box_end > range_end || box_end <= pos {
        return None;
    }
    Some((box_type, pos + header_len, box_end))
}

fn find_mp4_cover_in_range<R: Read + Seek>(
    r: &mut R,
    range_start: u64,
    range_end: u64,
    depth: usize,
    visited: &mut usize,
) -> Option<EmbeddedCover> {
    if depth >= MAX_MP4_DEPTH || range_start >= range_end {
        return None;
    }
    let mut pos = range_start;
    while pos + 8 <= range_end && *visited < MAX_CONTAINER_ITEMS {
        *visited += 1;
        let Some((box_type, content_start, box_end)) = read_mp4_box_header(r, pos, range_end)
        else {
            break;
        };
        match &box_type {
            b"moov" | b"udta" | b"ilst" => {
                if let Some(cover) =
                    find_mp4_cover_in_range(r, content_start, box_end, depth + 1, visited)
                {
                    return Some(cover);
                }
            }
            b"meta" => {
                // ISO BMFF `meta` is a FullBox (4 bytes version+flags before child boxes),
                // while some legacy QuickTime writers omit those 4 bytes.
                if content_start + 12 <= box_end
                    && let Some(cover) =
                        find_mp4_cover_in_range(r, content_start + 4, box_end, depth + 1, visited)
                {
                    return Some(cover);
                }
                if let Some(cover) =
                    find_mp4_cover_in_range(r, content_start, box_end, depth + 1, visited)
                {
                    return Some(cover);
                }
            }
            b"covr" => {
                if let Some(cover) = parse_mp4_covr_children(r, content_start, box_end, visited) {
                    return Some(cover);
                }
            }
            _ => {}
        }
        pos = box_end;
    }
    None
}

fn parse_mp4_covr_children<R: Read + Seek>(
    r: &mut R,
    range_start: u64,
    range_end: u64,
    visited: &mut usize,
) -> Option<EmbeddedCover> {
    let mut pos = range_start;
    while pos + 8 <= range_end && *visited < MAX_CONTAINER_ITEMS {
        *visited += 1;
        let Some((box_type, content_start, box_end)) = read_mp4_box_header(r, pos, range_end)
        else {
            break;
        };
        if &box_type == b"data" && content_start + 8 < box_end {
            // `data` box payload: [type_indicator:4][locale:4][image_bytes...]
            let img_start = content_start + 8;
            let img_len = (box_end - img_start) as usize;
            if img_len <= MAX_AUDIO_COVER_BYTES
                && r.seek(SeekFrom::Start(img_start)).is_ok()
                && let Some(raw) = read_bounded_vec(r, img_len, MAX_AUDIO_COVER_BYTES)
                && let Some(cover) = validate_cover(raw)
            {
                return Some(cover);
            }
        }
        pos = box_end;
    }
    None
}

/// Parses Ogg Vorbis / Ogg Opus comment headers across bounded multi-page packets.
fn parse_ogg<R: Read + Seek>(r: &mut R, file_len: u64) -> Option<EmbeddedCover> {
    let mut pos = 0u64;
    let mut target_serial: Option<u32> = None;
    let mut packet = Vec::new();
    let mut collecting = false;

    for _ in 0..MAX_OGG_PAGES {
        if pos + 27 > file_len {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let head = read_exact_array::<27, _>(r)?;
        if &head[..4] != b"OggS" || head[4] != 0 {
            break;
        }
        let header_type = head[5];
        let serial = u32::from_le_bytes([head[14], head[15], head[16], head[17]]);
        let num_segments = usize::from(head[26]);
        let seg_table_end = pos + 27 + num_segments as u64;
        if seg_table_end > file_len {
            break;
        }
        let mut segs = vec![0u8; num_segments];
        r.read_exact(&mut segs).ok()?;
        let body_len: usize = segs.iter().map(|&s| usize::from(s)).sum();
        let next_pos = seg_table_end.checked_add(body_len as u64)?;
        if next_pos > file_len {
            break;
        }

        // Bind to the first logical bitstream (BOS page).
        if target_serial.is_none() {
            if (header_type & 0x02) != 0 {
                target_serial = Some(serial);
            } else {
                break;
            }
        }
        if target_serial != Some(serial) {
            pos = next_pos;
            continue;
        }

        let mut continued = (header_type & 0x01) != 0;
        let mut body_offset = seg_table_end;

        // Reassemble packets split across Ogg segments & pages.
        // Per RFC 3533 §6, the page `continued` flag applies ONLY to the first packet on the page.
        let mut seg_idx = 0;
        while seg_idx < segs.len() {
            let mut pkt_chunk_len = 0usize;
            let mut pkt_complete = false;
            while seg_idx < segs.len() {
                let s = usize::from(segs[seg_idx]);
                pkt_chunk_len += s;
                seg_idx += 1;
                if s < 255 {
                    pkt_complete = true;
                    break;
                }
            }

            if !continued {
                packet.clear();
                collecting = true;
            }
            continued = false;
            if collecting {
                if packet.len().saturating_add(pkt_chunk_len) > MAX_OGG_PACKET_BYTES {
                    return None;
                }
                if pkt_chunk_len > 0 {
                    r.seek(SeekFrom::Start(body_offset)).ok()?;
                    let old_len = packet.len();
                    packet.resize(old_len + pkt_chunk_len, 0);
                    r.read_exact(&mut packet[old_len..]).ok()?;
                }
            }
            body_offset += pkt_chunk_len as u64;

            if pkt_complete && collecting {
                if let Some(comments) = extract_vorbis_or_opus_comments(&packet) {
                    return parse_vorbis_comments_for_cover(comments);
                }
                // Stop once we pass the initial header packets into audio frames.
                if !packet.starts_with(b"\x01vorbis")
                    && !packet.starts_with(b"OpusHead")
                    && !packet.starts_with(b"\x03vorbis")
                    && !packet.starts_with(b"OpusTags")
                {
                    return None;
                }
                packet.clear();
            }
        }

        pos = next_pos;
    }

    None
}

fn extract_vorbis_or_opus_comments(packet: &[u8]) -> Option<&[u8]> {
    if let Some(rest) = packet.strip_prefix(b"\x03vorbis") {
        Some(rest)
    } else {
        packet.strip_prefix(b"OpusTags")
    }
}

fn parse_vorbis_comments_for_cover(comments: &[u8]) -> Option<EmbeddedCover> {
    let read_u32_le = |off: &mut usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let bytes: [u8; 4] = comments.get(*off..end)?.try_into().ok()?;
        *off = end;
        Some(u32::from_le_bytes(bytes))
    };

    let mut off = 0usize;
    let vendor_len = read_u32_le(&mut off)? as usize;
    off = off.checked_add(vendor_len)?;
    let count = read_u32_le(&mut off)?.min(MAX_VORBIS_COMMENTS);

    let mut fallback: Option<EmbeddedCover> = None;
    for _ in 0..count {
        let len = read_u32_le(&mut off)? as usize;
        let end = off.checked_add(len)?;
        let entry = comments.get(off..end)?;
        off = end;

        let Some(eq) = entry.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = &entry[..eq];
        let val = &entry[eq + 1..];

        if key.eq_ignore_ascii_case(b"METADATA_BLOCK_PICTURE") {
            if val.len() <= (MAX_AUDIO_COVER_BYTES * 4) / 3 + 65_536
                && let Ok(decoded) = BASE64_STD.decode(val)
                && let Some((pic_type, cover)) = parse_flac_picture_block(&decoded)
            {
                if pic_type == PIC_TYPE_FRONT_COVER {
                    return Some(cover);
                }
                if fallback.is_none() {
                    fallback = Some(cover);
                }
            }
        } else if key.eq_ignore_ascii_case(b"COVERART")
            && fallback.is_none()
            && val.len() <= (MAX_AUDIO_COVER_BYTES * 4) / 3 + 1024
            && let Ok(decoded) = BASE64_STD.decode(val)
            && let Some(cover) = validate_cover(decoded)
        {
            fallback = Some(cover);
        }
    }

    fallback
}

/// Parses WAV (`RIFF....WAVE`) chunks for an embedded `id3 ` / `ID3 ` chunk.
fn parse_wav_id3<R: Read + Seek>(r: &mut R, file_len: u64) -> Option<EmbeddedCover> {
    let mut pos = 12u64;
    for _ in 0..MAX_CONTAINER_ITEMS {
        if pos + 8 > file_len {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let head = read_exact_array::<8, _>(r)?;
        let chunk_len = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
        let data_start = pos + 8;
        let chunk_end = data_start.checked_add(chunk_len)?;
        if chunk_end > file_len {
            break;
        }
        if head[..4].eq_ignore_ascii_case(b"id3 ") {
            let (cover, _) = parse_id3v2_at(r, data_start, chunk_end);
            if cover.is_some() {
                return cover;
            }
        }
        let padded = chunk_len.checked_add(chunk_len & 1)?;
        pos = data_start.checked_add(padded)?;
    }
    None
}

/// Parses AIFF / AIFC (`FORM....AIFF`) chunks for an embedded `ID3 ` chunk.
fn parse_aiff_id3<R: Read + Seek>(r: &mut R, file_len: u64) -> Option<EmbeddedCover> {
    let mut pos = 12u64;
    for _ in 0..MAX_CONTAINER_ITEMS {
        if pos + 8 > file_len {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let head = read_exact_array::<8, _>(r)?;
        let chunk_len = u64::from(u32::from_be_bytes([head[4], head[5], head[6], head[7]]));
        let data_start = pos + 8;
        let chunk_end = data_start.checked_add(chunk_len)?;
        if chunk_end > file_len {
            break;
        }
        if head[..4].eq_ignore_ascii_case(b"id3 ") {
            let (cover, _) = parse_id3v2_at(r, data_start, chunk_end);
            if cover.is_some() {
                return cover;
            }
        }
        let padded = chunk_len.checked_add(chunk_len & 1)?;
        pos = data_start.checked_add(padded)?;
    }
    None
}

const ASF_HEADER_OBJECT_GUID: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];
const ASF_EXT_CONTENT_DESC_GUID: [u8; 16] = [
    0x40, 0xA4, 0xD0, 0xD2, 0x07, 0xE3, 0xD2, 0x11, 0x97, 0xF0, 0x00, 0xA0, 0xC9, 0x5E, 0xA8, 0x50,
];
const ASF_HEADER_EXTENSION_GUID: [u8; 16] = [
    0xB5, 0x03, 0xBF, 0x5F, 0x2E, 0xA9, 0xCF, 0x11, 0x8E, 0xE3, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65,
];
const ASF_METADATA_LIBRARY_GUID: [u8; 16] = [
    0x94, 0x1C, 0x23, 0x44, 0x98, 0x94, 0xD1, 0x49, 0xA1, 0x41, 0x1D, 0x13, 0x4E, 0x45, 0x70, 0x54,
];
/// UTF-16LE NUL-terminated `"WM/Picture\0"` (22 bytes).
const WM_PICTURE_UTF16LE: [u8; 22] = [
    b'W', 0, b'M', 0, b'/', 0, b'P', 0, b'i', 0, b'c', 0, b't', 0, b'u', 0, b'r', 0, b'e', 0, 0, 0,
];

/// Parses ASF / WMA Header Object for `WM/Picture` in Extended Content Description or Metadata Library.
fn parse_asf<R: Read + Seek>(r: &mut R, file_len: u64) -> Option<EmbeddedCover> {
    if file_len < 30 {
        return None;
    }
    r.seek(SeekFrom::Start(0)).ok()?;
    let head = read_exact_array::<30, _>(r)?;
    if head[..16] != ASF_HEADER_OBJECT_GUID {
        return None;
    }
    let header_size = u64::from_le_bytes(head[16..24].try_into().ok()?);
    let obj_count = u32::from_le_bytes(head[24..28].try_into().ok()?);
    let header_end = header_size.min(file_len);
    if header_end < 30 {
        return None;
    }

    let mut pos = 30u64;
    let mut fallback: Option<EmbeddedCover> = None;
    for _ in 0..usize::try_from(obj_count)
        .unwrap_or(0)
        .min(MAX_CONTAINER_ITEMS)
    {
        if pos + 24 > header_end {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let obj = read_exact_array::<24, _>(r)?;
        let guid: [u8; 16] = obj[..16].try_into().ok()?;
        let obj_size = u64::from_le_bytes(obj[16..24].try_into().ok()?);
        if obj_size < 24 {
            break;
        }
        let obj_end = pos.checked_add(obj_size)?;
        if obj_end > header_end {
            break;
        }

        if guid == ASF_EXT_CONTENT_DESC_GUID {
            if let Some((pic_type, cover)) = parse_asf_ext_content(r, pos + 24, obj_end) {
                if pic_type == PIC_TYPE_FRONT_COVER {
                    return Some(cover);
                }
                if fallback.is_none() {
                    fallback = Some(cover);
                }
            }
        } else if guid == ASF_HEADER_EXTENSION_GUID && pos + 46 <= obj_end {
            // Skip reserved1 (16), reserved2 (2), extension_data_size (4).
            if let Some((pic_type, cover)) = parse_asf_header_ext(r, pos + 46, obj_end) {
                if pic_type == PIC_TYPE_FRONT_COVER {
                    return Some(cover);
                }
                if fallback.is_none() {
                    fallback = Some(cover);
                }
            }
        }
        pos = obj_end;
    }

    fallback
}

fn parse_asf_ext_content<R: Read + Seek>(
    r: &mut R,
    start: u64,
    end: u64,
) -> Option<(u32, EmbeddedCover)> {
    if start + 2 > end {
        return None;
    }
    r.seek(SeekFrom::Start(start)).ok()?;
    let count = usize::from(u16::from_le_bytes(read_exact_array::<2, _>(r)?));
    let mut pos = start + 2;
    let mut fallback = None;

    for _ in 0..count.min(MAX_CONTAINER_ITEMS) {
        if pos + 2 > end {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let name_len = u64::from(u16::from_le_bytes(read_exact_array::<2, _>(r)?));
        let name_start = pos + 2;
        let type_pos = name_start.checked_add(name_len)?;
        if type_pos + 4 > end {
            break;
        }
        let is_wm_pic = name_len == WM_PICTURE_UTF16LE.len() as u64
            && read_exact_array::<22, _>(r).is_some_and(|n| n == WM_PICTURE_UTF16LE);
        r.seek(SeekFrom::Start(type_pos)).ok()?;
        let meta = read_exact_array::<4, _>(r)?;
        let val_type = u16::from_le_bytes([meta[0], meta[1]]);
        let val_len = u64::from(u16::from_le_bytes([meta[2], meta[3]]));
        let val_start = type_pos + 4;
        let next_pos = val_start.checked_add(val_len)?;
        if next_pos > end {
            break;
        }
        // val_type == 1 is BYTE array.
        if is_wm_pic
            && val_type == 1
            && (val_len as usize) <= MAX_AUDIO_COVER_BYTES + 65_536
            && let Some(raw) = read_bounded_vec(r, val_len as usize, MAX_AUDIO_COVER_BYTES + 65_536)
            && let Some((pic_type, cover)) = parse_wm_picture_payload(&raw)
        {
            if pic_type == PIC_TYPE_FRONT_COVER {
                return Some((pic_type, cover));
            }
            if fallback.is_none() {
                fallback = Some((pic_type, cover));
            }
        }
        pos = next_pos;
    }

    fallback
}

fn parse_asf_header_ext<R: Read + Seek>(
    r: &mut R,
    mut pos: u64,
    end: u64,
) -> Option<(u32, EmbeddedCover)> {
    let mut fallback = None;
    for _ in 0..MAX_CONTAINER_ITEMS {
        if pos + 24 > end {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let obj = read_exact_array::<24, _>(r)?;
        let guid: [u8; 16] = obj[..16].try_into().ok()?;
        let obj_size = u64::from_le_bytes(obj[16..24].try_into().ok()?);
        if obj_size < 24 {
            break;
        }
        let obj_end = pos.checked_add(obj_size)?;
        if obj_end > end {
            break;
        }
        if guid == ASF_METADATA_LIBRARY_GUID && pos + 26 <= obj_end {
            r.seek(SeekFrom::Start(pos + 24)).ok()?;
            let count = usize::from(u16::from_le_bytes(read_exact_array::<2, _>(r)?));
            let mut rec_pos = pos + 26;
            for _ in 0..count.min(MAX_CONTAINER_ITEMS) {
                if rec_pos + 12 > obj_end {
                    break;
                }
                r.seek(SeekFrom::Start(rec_pos)).ok()?;
                let rh = read_exact_array::<12, _>(r)?;
                let name_len = u64::from(u16::from_le_bytes([rh[4], rh[5]]));
                let val_type = u16::from_le_bytes([rh[6], rh[7]]);
                let val_len = u64::from(u32::from_le_bytes([rh[8], rh[9], rh[10], rh[11]]));
                let name_start = rec_pos + 12;
                let val_start = name_start.checked_add(name_len)?;
                let next_rec = val_start.checked_add(val_len)?;
                if next_rec > obj_end {
                    break;
                }
                let is_wm_pic = name_len == WM_PICTURE_UTF16LE.len() as u64
                    && read_exact_array::<22, _>(r).is_some_and(|n| n == WM_PICTURE_UTF16LE);
                if is_wm_pic
                    && val_type == 1
                    && (val_len as usize) <= MAX_AUDIO_COVER_BYTES + 65_536
                    && r.seek(SeekFrom::Start(val_start)).is_ok()
                    && let Some(raw) =
                        read_bounded_vec(r, val_len as usize, MAX_AUDIO_COVER_BYTES + 65_536)
                    && let Some((pic_type, cover)) = parse_wm_picture_payload(&raw)
                {
                    if pic_type == PIC_TYPE_FRONT_COVER {
                        return Some((pic_type, cover));
                    }
                    if fallback.is_none() {
                        fallback = Some((pic_type, cover));
                    }
                }
                rec_pos = next_rec;
            }
        }
        pos = obj_end;
    }
    fallback
}

/// Parses ASF `WM/Picture` binary payload: `[pic_type:1][data_len:4 LE][mime UTF-16LE\0\0][desc UTF-16LE\0\0][image]`.
fn parse_wm_picture_payload(payload: &[u8]) -> Option<(u32, EmbeddedCover)> {
    if payload.len() < 12 {
        return None;
    }
    let pic_type = u32::from(payload[0]);
    let data_len = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]) as usize;
    if data_len == 0 || data_len > MAX_AUDIO_COVER_BYTES {
        return None;
    }
    let after_mime = skip_id3_text(payload, 5, 1)?;
    let data_start = skip_id3_text(payload, after_mime, 1)?;
    let data_end = data_start.checked_add(data_len)?;
    let img = payload.get(data_start..data_end)?;
    let cover = validate_cover(img.to_vec())?;
    Some((pic_type, cover))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png() -> Vec<u8> {
        let mut v = Vec::from(*b"\x89PNG\r\n\x1a\n");
        v.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1]);
        v
    }

    fn sample_jpeg() -> Vec<u8> {
        vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0xFF, 0xD9,
        ]
    }

    fn encode_synchsafe(n: u32) -> [u8; 4] {
        [
            ((n >> 21) & 0x7F) as u8,
            ((n >> 14) & 0x7F) as u8,
            ((n >> 7) & 0x7F) as u8,
            (n & 0x7F) as u8,
        ]
    }

    fn build_id3v23_apic(pic_type: u8, mime: &[u8], img: &[u8]) -> Vec<u8> {
        let mut apic = Vec::new();
        apic.push(0); // ISO-8859-1
        apic.extend_from_slice(mime);
        apic.push(0);
        apic.push(pic_type);
        apic.extend_from_slice(b"cover\0");
        apic.extend_from_slice(img);

        let mut frame = Vec::new();
        frame.extend_from_slice(b"APIC");
        frame.extend_from_slice(&(apic.len() as u32).to_be_bytes());
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(&apic);
        frame
    }

    fn wrap_id3(major: u8, flags: u8, frames: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"ID3");
        out.push(major);
        out.push(0);
        out.push(flags);
        out.extend_from_slice(&encode_synchsafe(frames.len() as u32));
        out.extend_from_slice(frames);
        out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64]); // Mock MP3 audio frame.
        out
    }

    fn build_flac_picture_bytes(pic_type: u32, mime: &[u8], img: &[u8]) -> Vec<u8> {
        let mut block = Vec::new();
        block.extend_from_slice(&pic_type.to_be_bytes());
        block.extend_from_slice(&(mime.len() as u32).to_be_bytes());
        block.extend_from_slice(mime);
        block.extend_from_slice(&0u32.to_be_bytes()); // desc len
        block.extend_from_slice(&[0u8; 16]); // w, h, depth, colors
        block.extend_from_slice(&(img.len() as u32).to_be_bytes());
        block.extend_from_slice(img);
        block
    }

    #[test]
    fn extracts_id3v23_apic_and_prefers_front_cover() {
        let back = sample_png();
        let front = sample_jpeg();
        let mut frames = build_id3v23_apic(4, b"image/png", &back);
        frames.extend_from_slice(&build_id3v23_apic(3, b"image/jpeg", &front));
        let mp3 = wrap_id3(3, 0, &frames);
        let cover = extract_embedded_cover_from_reader(&mut Cursor::new(&mp3)).unwrap();
        assert_eq!(cover.bytes, front);
    }

    #[test]
    fn rejects_id3_external_url_link_and_falls_back_to_embedded_image() {
        let mut frames = build_id3v23_apic(3, b"-->", b"https://example.invalid/cover.jpg");
        let valid = sample_png();
        frames.extend_from_slice(&build_id3v23_apic(0, b"image/png", &valid));
        let mp3 = wrap_id3(3, 0, &frames);
        let cover = extract_embedded_cover_from_reader(&mut Cursor::new(&mp3)).unwrap();
        assert_eq!(cover.bytes, valid);
    }

    #[test]
    fn extracts_id3v24_unsync_and_data_length_indicator() {
        let jpeg = sample_jpeg();
        let mut raw_apic = vec![3]; // UTF-8
        raw_apic.extend_from_slice(b"image/jpeg\0");
        raw_apic.push(3);
        raw_apic.extend_from_slice(b"front\0");
        raw_apic.extend_from_slice(&jpeg);
        // Unsynchronise 0xFF bytes.
        let mut unsynced = Vec::new();
        for &b in &raw_apic {
            unsynced.push(b);
            if b == 0xFF {
                unsynced.push(0x00);
            }
        }
        let mut payload = Vec::new();
        payload.extend_from_slice(&encode_synchsafe(raw_apic.len() as u32)); // data length indicator
        payload.extend_from_slice(&unsynced);

        let mut frame = Vec::new();
        frame.extend_from_slice(b"APIC");
        frame.extend_from_slice(&encode_synchsafe(payload.len() as u32));
        frame.extend_from_slice(&[0x00, 0x03]); // unsync + data-length-indicator
        frame.extend_from_slice(&payload);
        let mp3 = wrap_id3(4, 0, &frame);
        let cover = extract_embedded_cover_from_reader(&mut Cursor::new(&mp3)).unwrap();
        assert_eq!(cover.bytes, jpeg);
    }

    #[test]
    fn extracts_id3v22_pic_frame() {
        let jpeg = sample_jpeg();
        let mut pic = vec![0];
        pic.extend_from_slice(b"JPG");
        pic.push(3);
        pic.push(0); // empty description
        pic.extend_from_slice(&jpeg);
        let len = pic.len();
        let mut frame = Vec::new();
        frame.extend_from_slice(b"PIC");
        frame.extend_from_slice(&[(len >> 16) as u8, (len >> 8) as u8, len as u8]);
        frame.extend_from_slice(&pic);
        let mp3 = wrap_id3(2, 0, &frame);
        let cover = extract_embedded_cover_from_reader(&mut Cursor::new(&mp3)).unwrap();
        assert_eq!(cover.bytes, jpeg);
    }

    #[test]
    fn extracts_flac_picture_block_including_after_leading_id3() {
        let png = sample_png();
        let pic = build_flac_picture_bytes(3, b"image/png", &png);
        let mut flac = Vec::from(*b"fLaC");
        let len = pic.len();
        flac.push(0x80 | 6); // last block, type 6 PICTURE
        flac.extend_from_slice(&[(len >> 16) as u8, (len >> 8) as u8, len as u8]);
        flac.extend_from_slice(&pic);

        let direct = extract_embedded_cover_from_reader(&mut Cursor::new(&flac)).unwrap();
        assert_eq!(direct.bytes, png);

        // Prepend an empty ID3v2 header before `fLaC`.
        let mut prefixed = Vec::new();
        prefixed.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x00");
        prefixed.extend_from_slice(&flac);
        let after_id3 = extract_embedded_cover_from_reader(&mut Cursor::new(&prefixed)).unwrap();
        assert_eq!(after_id3.bytes, png);
    }

    #[test]
    fn extracts_mp4_m4a_covr_atom() {
        fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            out
        }
        let jpeg = sample_jpeg();
        let mut data_payload = vec![0, 0, 0, 13, 0, 0, 0, 0]; // type 13 = JPEG
        data_payload.extend_from_slice(&jpeg);
        let covr = mp4_box(b"covr", &mp4_box(b"data", &data_payload));
        let ilst = mp4_box(b"ilst", &covr);
        let mut meta_payload = vec![0, 0, 0, 0]; // FullBox version + flags
        meta_payload.extend_from_slice(&ilst);
        let meta = mp4_box(b"meta", &meta_payload);
        let udta = mp4_box(b"udta", &meta);
        let moov = mp4_box(b"moov", &udta);
        let mut m4a = mp4_box(b"ftyp", b"M4A \x00\x00\x00\x00M4A mp42");
        m4a.extend_from_slice(&moov);

        let cover = extract_embedded_cover_from_reader(&mut Cursor::new(&m4a)).unwrap();
        assert_eq!(cover.bytes, jpeg);
    }

    #[test]
    fn extracts_ogg_opus_metadata_block_picture() {
        fn ogg_page(header_type: u8, serial: u32, seq: u32, payload: &[u8]) -> Vec<u8> {
            let mut segs = Vec::new();
            let mut rem = payload.len();
            while rem >= 255 {
                segs.push(255u8);
                rem -= 255;
            }
            segs.push(rem as u8);
            let mut page = Vec::new();
            page.extend_from_slice(b"OggS");
            page.push(0); // version
            page.push(header_type);
            page.extend_from_slice(&0u64.to_le_bytes()); // granule
            page.extend_from_slice(&serial.to_le_bytes());
            page.extend_from_slice(&seq.to_le_bytes());
            page.extend_from_slice(&0u32.to_le_bytes()); // checksum (not checked by tag reader)
            page.push(segs.len() as u8);
            page.extend_from_slice(&segs);
            page.extend_from_slice(payload);
            page
        }

        let png = sample_png();
        let b64 = BASE64_STD.encode(build_flac_picture_bytes(3, b"image/png", &png));
        let entry = format!("METADATA_BLOCK_PICTURE={b64}");

        let mut opus_tags = Vec::from(*b"OpusTags");
        opus_tags.extend_from_slice(&4u32.to_le_bytes());
        opus_tags.extend_from_slice(b"iris");
        opus_tags.extend_from_slice(&1u32.to_le_bytes());
        opus_tags.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        opus_tags.extend_from_slice(entry.as_bytes());

        let mut ogg = ogg_page(
            0x02,
            42,
            0,
            b"OpusHead\x01\x02\x00\x00\x80\xBB\x00\x00\x00\x00\x00",
        );
        ogg.extend_from_slice(&ogg_page(0x00, 42, 1, &opus_tags));

        let cover = extract_embedded_cover_from_reader(&mut Cursor::new(&ogg)).unwrap();
        assert_eq!(cover.bytes, png);
    }

    #[test]
    fn extracts_wav_and_aiff_embedded_id3_cover() {
        let jpeg = sample_jpeg();
        let id3 = wrap_id3(3, 0, &build_id3v23_apic(3, b"image/jpeg", &jpeg));

        // WAV
        let mut wav = Vec::from(*b"RIFF");
        let riff_size = (4 + 8 + id3.len() + (id3.len() & 1)) as u32;
        wav.extend_from_slice(&riff_size.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"id3 ");
        wav.extend_from_slice(&(id3.len() as u32).to_le_bytes());
        wav.extend_from_slice(&id3);
        if id3.len() & 1 != 0 {
            wav.push(0);
        }
        assert_eq!(
            extract_embedded_cover_from_reader(&mut Cursor::new(&wav))
                .unwrap()
                .bytes,
            jpeg
        );

        // AIFF
        let mut aiff = Vec::from(*b"FORM");
        aiff.extend_from_slice(&riff_size.to_be_bytes());
        aiff.extend_from_slice(b"AIFF");
        aiff.extend_from_slice(b"ID3 ");
        aiff.extend_from_slice(&(id3.len() as u32).to_be_bytes());
        aiff.extend_from_slice(&id3);
        if id3.len() & 1 != 0 {
            aiff.push(0);
        }
        assert_eq!(
            extract_embedded_cover_from_reader(&mut Cursor::new(&aiff))
                .unwrap()
                .bytes,
            jpeg
        );
    }

    #[test]
    fn rejects_corrupted_truncated_and_looping_containers_safely() {
        for bad in [
            b"".as_slice(),
            b"ID3\x03\x00\x00\x7F\x7F\x7F\x7F", // huge claimed tag size
            b"fLaC\x86\xFF\xFF\xFF",             // truncated FLAC picture
            b"\x00\x00\x00\x08ftyp\x00\x00\x00\x04moov", // invalid MP4 box size < 8
            b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\xFF",
            b"RIFF\xFF\xFF\xFF\xFFWAVEid3 \xFF\xFF\xFF\xFF",
        ] {
            assert!(extract_embedded_cover_from_reader(&mut Cursor::new(bad)).is_none());
        }
    }

    #[test]
    fn magic_check_accepts_tiff_and_rejects_unsupported_bmp_allowing_jpeg_fallback() {
        let bmp = b"BM\x36\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00\x28\x00";
        assert!(!is_supported_cover_image_magic(bmp));
        let tiff_le = b"II\x2A\x00\x08\x00\x00\x00\x00\x00\x00\x00";
        let tiff_be = b"MM\x00\x2A\x00\x00\x00\x08\x00\x00\x00\x00";
        assert!(is_supported_cover_image_magic(tiff_le));
        assert!(is_supported_cover_image_magic(tiff_be));

        // A Front Cover BMP must NOT shadow a valid fallback JPEG in the same ID3 tag.
        let jpeg = sample_jpeg();
        let mut frames = Vec::new();
        frames.extend_from_slice(&build_id3v23_apic(3, b"image/bmp", bmp));
        frames.extend_from_slice(&build_id3v23_apic(0, b"image/jpeg", &jpeg));
        let id3 = wrap_id3(3, 0, &frames);
        let cover = extract_embedded_cover_from_reader(&mut Cursor::new(&id3)).unwrap();
        assert_eq!(cover.bytes, jpeg);
    }

    #[test]
    fn ogg_continued_flag_applies_only_to_first_packet_on_multi_packet_page() {
        let png = sample_png();
        let pic = build_flac_picture_bytes(3, b"image/png", &png);
        let b64 = BASE64_STD.encode(&pic);
        let entry = format!("METADATA_BLOCK_PICTURE={b64}");

        let mut opus_tags = Vec::from(*b"OpusTags");
        opus_tags.extend_from_slice(&4u32.to_le_bytes());
        opus_tags.extend_from_slice(b"iris");
        opus_tags.extend_from_slice(&1u32.to_le_bytes());
        opus_tags.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        opus_tags.extend_from_slice(entry.as_bytes());

        // Page 0 (BOS): OpusHead split across pages (last lacing value = 255 -> unfinished).
        let mut page0 = Vec::from(*b"OggS");
        page0.push(0); // version
        page0.push(0x02); // BOS
        page0.extend_from_slice(&0u64.to_le_bytes());
        page0.extend_from_slice(&77u32.to_le_bytes());
        page0.extend_from_slice(&0u32.to_le_bytes());
        page0.extend_from_slice(&0u32.to_le_bytes());
        page0.push(1); // 1 segment of 255 bytes (continued onto next page)
        page0.push(255);
        let mut head_part1 = Vec::from(*b"OpusHead");
        head_part1.resize(255, 0);
        page0.extend_from_slice(&head_part1);

        // Page 1 (`header_type = 0x01`, continued): finishes Packet 1 (4 bytes) AND carries
        // Packet 2 (`OpusTags`) on the SAME page. Per RFC 3533 §6, `continued` only applies
        // to Packet 1, so Packet 2 MUST start fresh and yield the embedded cover.
        let mut page1 = Vec::from(*b"OggS");
        page1.push(0);
        page1.push(0x01); // continued
        page1.extend_from_slice(&0u64.to_le_bytes());
        page1.extend_from_slice(&77u32.to_le_bytes());
        page1.extend_from_slice(&1u32.to_le_bytes());
        page1.extend_from_slice(&0u32.to_le_bytes());
        let mut segs = vec![4u8]; // tail of OpusHead (terminates Packet 1)
        let mut rem = opus_tags.len();
        while rem >= 255 {
            segs.push(255);
            rem -= 255;
        }
        segs.push(rem as u8); // terminates Packet 2
        page1.push(segs.len() as u8);
        page1.extend_from_slice(&segs);
        page1.extend_from_slice(&[0u8; 4]);
        page1.extend_from_slice(&opus_tags);

        let mut ogg = page0;
        ogg.extend_from_slice(&page1);
        let cover = extract_embedded_cover_from_reader(&mut Cursor::new(&ogg))
            .expect("multi-packet continued Ogg page must extract OpusTags cover");
        assert_eq!(cover.bytes, png);
    }
}
