//! Pure-Rust MP3 direct sparse loudness scanner powered by `nanomp3-core`
//! (`MIT OR Apache-2.0`, `#![forbid(unsafe_code)]`, zero allocations).
//!
//! Skips ID3v2/ID3v1/APEv2 tags, honors Xing/Info VBR TOC tables when present,
//! and decodes tiny 16 KiB windows at 32–96 evenly-spaced positions—reading
//! ~1–1.5 MiB total even for a 2-hour 110+ MiB MP3 in ~3–5 ms.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use iris_base::rt::CancelToken;
use nanomp3_core::{DecodeError, Decoder, MAX_SAMPLES_PER_FRAME};

use super::pcm::read_up_to;
use super::{CURVE_POINTS, record_bucket, sparse_probe_count};

const PROBE_READ_BYTES: usize = 16 * 1024;
const TARGET_FRAMES_PER_PROBE: usize = 4;
const HEADER_SCAN_BYTES: usize = 32 * 1024;
const MAX_ID3V2_BYTES: u64 = 24 * 1024 * 1024;

/// Scans a standalone MP3 file directly via byte-offset/Xing-TOC sparse probes.
/// Returns `None` if the file does not start with valid MPEG audio frames.
pub(super) fn scan_mp3_file(
    file: &mut File,
    file_len: u64,
    duration: f64,
    cancel: &CancelToken,
) -> Option<Vec<(f64, u64)>> {
    let audio_start = skip_id3v2(file, file_len)?;
    let audio_end = strip_trailing_tags(file, file_len, audio_start);
    let audio_len = audio_end.checked_sub(audio_start)?;
    if audio_len < 128 {
        return None;
    }

    // Verify the stream begins with valid MPEG audio and extract optional Xing/Info TOC.
    file.seek(SeekFrom::Start(audio_start)).ok()?;
    let mut head = vec![0u8; HEADER_SCAN_BYTES.min(audio_len as usize)];
    let head_n = read_up_to(file, &mut head)?;
    let (first_sync, xing_toc) = inspect_mp3_head(&head[..head_n])?;
    let stream_start = audio_start.saturating_add(first_sync as u64);
    let stream_len = audio_end.checked_sub(stream_start)?;
    if stream_len < 128 {
        return None;
    }

    let probes = if duration < 60. {
        (duration as usize * 2).clamp(32, 96)
    } else {
        sparse_probe_count(duration)
    };
    let mut energy = vec![(0_f64, 0_u64); CURVE_POINTS];
    let mut buf = vec![0u8; PROBE_READ_BYTES];
    let mut pcm = [0_f32; MAX_SAMPLES_PER_FRAME];
    let mut hits = 0usize;

    for i in 0..probes {
        if cancel.is_cancelled() {
            return None;
        }
        let frac = (i as f64 + 0.5) / probes as f64;
        let rel_off = match &xing_toc {
            Some(toc) => xing_toc_offset(toc, frac, stream_len),
            None => (frac * stream_len as f64) as u64,
        };
        let read_pos = stream_start
            .saturating_add(rel_off)
            .min(audio_end.saturating_sub(128));
        file.seek(SeekFrom::Start(read_pos)).ok()?;
        let max_to_read = (audio_end.saturating_sub(read_pos) as usize).min(buf.len());
        let n = read_up_to(file, &mut buf[..max_to_read])?;
        if n < 32 {
            continue;
        }
        if let Some(rms) = decode_mp3_window_rms(&buf[..n], &mut pcm, TARGET_FRAMES_PER_PROBE) {
            let pos = frac * duration;
            record_bucket(&mut energy, pos, duration, rms);
            hits += 1;
        }
    }

    (hits >= (probes / 2).max(1)).then_some(energy)
}

/// Decodes one or more MP3 frames from a container packet (e.g. MKV `A_MPEG/L3`
/// or MP4 `.mp3`) and returns normalized RMS.
pub(super) fn decode_mp3_packet_rms(bytes: &[u8]) -> Option<f32> {
    let mut pcm = [0_f32; MAX_SAMPLES_PER_FRAME];
    decode_mp3_window_rms(bytes, &mut pcm, TARGET_FRAMES_PER_PROBE)
}

fn decode_mp3_window_rms(
    data: &[u8],
    pcm: &mut [f32; MAX_SAMPLES_PER_FRAME],
    max_frames: usize,
) -> Option<f32> {
    let mut decoder = Decoder::new();
    let mut slice = data;
    let mut sum = 0_f64;
    let mut count = 0_u64;
    let mut decoded_frames = 0usize;
    let mut attempts = 0usize;

    while !slice.is_empty() && decoded_frames < max_frames && attempts < 32 {
        attempts += 1;
        let (consumed, result) = decoder.decode(slice, pcm);
        match result {
            Ok(info) => {
                let n = info
                    .samples_produced
                    .saturating_mul(info.channels.num() as usize)
                    .min(pcm.len());
                for &s in &pcm[..n] {
                    if s.is_finite() {
                        let v = f64::from(s.clamp(-2., 2.));
                        sum += v * v;
                        count += 1;
                    }
                }
                decoded_frames += 1;
            }
            Err(DecodeError::ReservoirUnavailable(_)) => {}
            Err(_) => {
                if consumed == 0 {
                    break;
                }
            }
        }
        if consumed == 0 {
            break;
        }
        slice = &slice[consumed..];
    }

    (count > 0).then(|| (sum / count as f64).sqrt() as f32)
}

fn skip_id3v2(file: &mut File, file_len: u64) -> Option<u64> {
    let mut pos = 0_u64;
    for _ in 0..4 {
        if pos + 10 > file_len {
            break;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 10];
        file.read_exact(&mut hdr).ok()?;
        if &hdr[0..3] != b"ID3" || hdr[3] == 0xFF || hdr[4] == 0xFF {
            break;
        }
        if (hdr[6] | hdr[7] | hdr[8] | hdr[9]) & 0x80 != 0 {
            break;
        }
        let size = (u64::from(hdr[6]) << 21)
            | (u64::from(hdr[7]) << 14)
            | (u64::from(hdr[8]) << 7)
            | u64::from(hdr[9]);
        let footer = if (hdr[5] & 0x10) != 0 { 10 } else { 0 };
        let next = pos
            .checked_add(10)?
            .checked_add(size)?
            .checked_add(footer)?;
        if next > file_len || next > MAX_ID3V2_BYTES {
            return None;
        }
        pos = next;
    }
    Some(pos)
}

fn strip_trailing_tags(file: &mut File, file_len: u64, audio_start: u64) -> u64 {
    let mut end = file_len;
    if end.saturating_sub(audio_start) >= 128 {
        let mut tag = [0u8; 3];
        if file.seek(SeekFrom::Start(end - 128)).is_ok()
            && file.read_exact(&mut tag).is_ok()
            && &tag == b"TAG"
        {
            end -= 128;
        }
    }
    if end.saturating_sub(audio_start) >= 32 {
        let mut ape = [0u8; 32];
        if file.seek(SeekFrom::Start(end - 32)).is_ok()
            && file.read_exact(&mut ape).is_ok()
            && &ape[0..8] == b"APETAGEX"
        {
            let ape_size = u64::from(u32::from_le_bytes([ape[12], ape[13], ape[14], ape[15]]));
            let flags = u32::from_le_bytes([ape[20], ape[21], ape[22], ape[23]]);
            let has_header = (flags & (1 << 31)) != 0;
            let total = ape_size.saturating_add(if has_header { 32 } else { 0 });
            if total < end.saturating_sub(audio_start) {
                end -= total;
            }
        }
    }
    end
}

/// Validates that `head` contains a valid MPEG audio frame header (and a second
/// matching frame or valid decodable frame) and extracts an optional 100-byte
/// Xing/Info TOC table.
fn inspect_mp3_head(head: &[u8]) -> Option<(usize, Option<[u8; 100]>)> {
    let limit = head.len().saturating_sub(4);
    for i in 0..limit {
        let Some((frame_len, side_info_len)) = parse_mpeg_header(&head[i..]) else {
            continue;
        };
        if i + frame_len + 4 <= head.len() && parse_mpeg_header(&head[i + frame_len..]).is_some() {
            // Look for Xing/Info tag right after the 4-byte header + side_info.
            let xing_off = i + 4 + side_info_len;
            let toc = parse_xing_toc(head.get(xing_off..)?);
            let audio_off = if toc.is_some()
                || head
                    .get(xing_off..xing_off + 4)
                    .is_some_and(|t| t == b"Xing" || t == b"Info")
            {
                i + frame_len
            } else {
                i
            };
            return Some((audio_off, toc));
        }
    }
    // Single-frame / short buffer fallback: ask nanomp3-core if a real frame decodes.
    let mut pcm = [0_f32; MAX_SAMPLES_PER_FRAME];
    let mut dec = Decoder::new();
    let (consumed, res) = dec.decode(head, &mut pcm);
    if res.is_ok() || matches!(res, Err(DecodeError::ReservoirUnavailable(_))) && consumed > 0 {
        return Some((0, None));
    }
    None
}

fn parse_xing_toc(tag: &[u8]) -> Option<[u8; 100]> {
    if tag.len() < 8 || (&tag[0..4] != b"Xing" && &tag[0..4] != b"Info") {
        return None;
    }
    let flags = u32::from_be_bytes([tag[4], tag[5], tag[6], tag[7]]);
    if (flags & 0x04) == 0 {
        return None;
    }
    let mut off = 8usize;
    if (flags & 0x01) != 0 {
        off += 4; // frames
    }
    if (flags & 0x02) != 0 {
        off += 4; // bytes
    }
    let slice = tag.get(off..off + 100)?;
    // Reject all-zero dummy TOC tables.
    if slice.iter().all(|&b| b == 0) {
        return None;
    }
    slice.try_into().ok()
}

fn xing_toc_offset(toc: &[u8; 100], frac: f64, stream_len: u64) -> u64 {
    let pct = (frac.clamp(0., 1.) * 100.).min(99.999);
    let idx = pct.floor() as usize;
    let a = f64::from(toc[idx.min(99)]);
    let b = if idx + 1 < 100 {
        f64::from(toc[idx + 1])
    } else {
        256.
    };
    let interp = a + (b - a) * (pct - idx as f64);
    ((interp / 256.) * stream_len as f64) as u64
}

/// Parses a 4-byte MPEG Layer III header, returning `(frame_bytes, side_info_bytes)`.
fn parse_mpeg_header(b: &[u8]) -> Option<(usize, usize)> {
    if b.len() < 4 || b[0] != 0xFF || (b[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version = (b[1] >> 3) & 0x03; // 3 = MPEG1, 2 = MPEG2, 0 = MPEG2.5
    let layer = (b[1] >> 1) & 0x03; // 1 = Layer III
    let br_idx = usize::from((b[2] >> 4) & 0x0F);
    let sr_idx = usize::from((b[2] >> 2) & 0x03);
    let padding = usize::from((b[2] >> 1) & 0x01);
    let mode = (b[3] >> 6) & 0x03; // 3 = mono
    if version == 1 || layer != 1 || br_idx == 0 || br_idx == 15 || sr_idx == 3 {
        return None;
    }

    const BR_V1_L3: [usize; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const BR_V2_L3: [usize; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    const SR_V1: [usize; 4] = [44_100, 48_000, 32_000, 0];
    const SR_V2: [usize; 4] = [22_050, 24_000, 16_000, 0];
    const SR_V25: [usize; 4] = [11_025, 12_000, 8_000, 0];

    let (bitrate, sample_rate, coeff, side_info) = match version {
        3 => (
            BR_V1_L3[br_idx] * 1_000,
            SR_V1[sr_idx],
            144,
            if mode == 3 { 17 } else { 32 },
        ),
        2 => (
            BR_V2_L3[br_idx] * 1_000,
            SR_V2[sr_idx],
            72,
            if mode == 3 { 9 } else { 17 },
        ),
        0 => (
            BR_V2_L3[br_idx] * 1_000,
            SR_V25[sr_idx],
            72,
            if mode == 3 { 9 } else { 17 },
        ),
        _ => return None,
    };
    let frame_len = coeff * bitrate / sample_rate + padding;
    (frame_len >= 24).then_some((frame_len, side_info))
}
