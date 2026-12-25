//! Pure-Rust ISOBMFF (`MP4 / M4A / MOV`) audio-only sparse loudness scanner.
//!
//! Skips `mdat` in O(1), parses `moov -> trak -> mdia -> minf -> stbl`, and
//! reads ONLY tiny audio sample chunks for PCM, FLAC, or MP3 tracks—zero video
//! bytes read even on multi-gigabyte 4K MOV/MP4 files.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use iris_base::rt::CancelToken;

use super::flac::{FlacStreamInfo, decode_flac_packet_rms, parse_streaminfo};
use super::mp3::decode_mp3_packet_rms;
use super::pcm::{PcmFormat, pcm_rms};
use super::{CURVE_POINTS, record_bucket, sparse_probe_count};

const MAX_TOP_BOXES: usize = 128;
const MAX_MOOV_BYTES: usize = 16 * 1024 * 1024;
const MAX_SAMPLE_READ_BYTES: usize = 64 * 1024;

enum Mp4AudioCodec {
    Pcm {
        format: PcmFormat,
        frame_bytes: usize,
    },
    Flac(FlacStreamInfo),
    Mp3,
}

/// Scans an MP4/M4A/MOV container directly when the selected audio track uses
/// PCM, FLAC, or MP3. Returns `None` for AAC/ALAC/Opus/etc. so `libmpv` handles
/// them cleanly.
pub(super) fn scan_mp4_file(
    file: &mut File,
    file_len: u64,
    audio_track_1based: i64,
    duration: f64,
    cancel: &CancelToken,
) -> Option<Vec<(f64, u64)>> {
    if audio_track_1based <= 0 {
        return None;
    }
    let moov = read_moov(file, file_len)?;
    let stbl = find_selected_audio_stbl(&moov, audio_track_1based as usize)?;
    let codec = parse_audio_stsd(stbl.stsd)?;
    let chunk_offsets = parse_chunk_offsets(stbl.stco, stbl.co64)?;
    if chunk_offsets.is_empty() {
        return None;
    }
    let (default_size, sample_sizes) = parse_stsz(stbl.stsz)?;
    let stsc = parse_stsc(stbl.stsc)?;
    if stsc.is_empty() {
        return None;
    }

    let probes = if duration < 60. {
        (duration as usize * 2).clamp(32, 96)
    } else {
        sparse_probe_count(duration)
    }
    .min(chunk_offsets.len());

    let mut energy = vec![(0_f64, 0_u64); CURVE_POINTS];
    let mut buf = Vec::with_capacity(MAX_SAMPLE_READ_BYTES);
    let mut hits = 0usize;

    for i in 0..probes {
        if cancel.is_cancelled() {
            return None;
        }
        let frac = (i as f64 + 0.5) / probes as f64;
        let chunk_idx =
            ((frac * chunk_offsets.len() as f64).floor() as usize).min(chunk_offsets.len() - 1);
        let offset = chunk_offsets[chunk_idx];
        if offset >= file_len {
            continue;
        }
        let samples_in_chunk = samples_per_chunk_at(&stsc, (chunk_idx + 1) as u32);
        let read_len = match &codec {
            Mp4AudioCodec::Pcm { frame_bytes, .. } => {
                let want = (samples_in_chunk as usize)
                    .saturating_mul(*frame_bytes)
                    .max(*frame_bytes * 256);
                want.min(MAX_SAMPLE_READ_BYTES)
            }
            Mp4AudioCodec::Flac(_) | Mp4AudioCodec::Mp3 => {
                if default_size > 0 {
                    (default_size as usize).min(MAX_SAMPLE_READ_BYTES)
                } else {
                    let first_sample = first_sample_of_chunk(&stsc, chunk_idx as u32);
                    sample_sizes
                        .get(first_sample)
                        .copied()
                        .unwrap_or(8_192)
                        .min(MAX_SAMPLE_READ_BYTES as u32) as usize
                }
            }
        };
        let clamped = (read_len as u64).min(file_len - offset) as usize;
        if clamped < 16 {
            continue;
        }
        buf.clear();
        buf.resize(clamped, 0);
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut buf).ok()?;

        let rms = match &codec {
            Mp4AudioCodec::Pcm { format, .. } => pcm_rms(&buf, *format),
            Mp4AudioCodec::Flac(info) => decode_flac_packet_rms(&buf, info),
            Mp4AudioCodec::Mp3 => decode_mp3_packet_rms(&buf),
        };
        if let Some(rms) = rms {
            record_bucket(&mut energy, frac * duration, duration, rms);
            hits += 1;
        }
    }

    (hits >= (probes / 2).max(1)).then_some(energy)
}

fn read_moov(file: &mut File, file_len: u64) -> Option<Vec<u8>> {
    let mut pos = 0_u64;
    let mut saw_ftyp = false;
    for _ in 0..MAX_TOP_BOXES {
        if pos + 8 > file_len {
            break;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 8];
        file.read_exact(&mut hdr).ok()?;
        let raw_size = u64::from(u32::from_be_bytes(hdr[0..4].try_into().ok()?));
        let kind = &hdr[4..8];
        let (box_size, body_off) = if raw_size == 1 {
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext).ok()?;
            (u64::from_be_bytes(ext), pos + 16)
        } else if raw_size == 0 {
            (file_len - pos, pos + 8)
        } else {
            (raw_size, pos + 8)
        };
        if box_size < body_off - pos || pos.checked_add(box_size)? > file_len {
            return None;
        }
        if kind == b"ftyp" {
            saw_ftyp = true;
        } else if kind == b"moov" {
            if !saw_ftyp {
                return None;
            }
            let body_len = (pos + box_size - body_off) as usize;
            if body_len > MAX_MOOV_BYTES {
                return None;
            }
            let mut buf = vec![0u8; body_len];
            file.seek(SeekFrom::Start(body_off)).ok()?;
            file.read_exact(&mut buf).ok()?;
            return Some(buf);
        }
        pos += box_size;
    }
    None
}

struct AudioStbl<'a> {
    stsd: &'a [u8],
    stsc: &'a [u8],
    stsz: &'a [u8],
    stco: Option<&'a [u8]>,
    co64: Option<&'a [u8]>,
}

fn find_selected_audio_stbl<'a>(moov: &'a [u8], target_1based: usize) -> Option<AudioStbl<'a>> {
    let mut audio_seen = 0usize;
    for (kind, trak) in BoxIter::new(moov) {
        if kind != b"trak" {
            continue;
        }
        let Some(mdia) = find_child(trak, b"mdia") else {
            continue;
        };
        let Some(hdlr) = find_child(mdia, b"hdlr") else {
            continue;
        };
        if hdlr.get(8..12) != Some(b"soun") {
            continue;
        }
        audio_seen += 1;
        if audio_seen != target_1based {
            continue;
        }
        let minf = find_child(mdia, b"minf")?;
        let stbl = find_child(minf, b"stbl")?;
        return Some(AudioStbl {
            stsd: find_child(stbl, b"stsd")?,
            stsc: find_child(stbl, b"stsc")?,
            stsz: find_child(stbl, b"stsz")?,
            stco: find_child(stbl, b"stco"),
            co64: find_child(stbl, b"co64"),
        });
    }
    None
}

fn parse_audio_stsd(stsd: &[u8]) -> Option<Mp4AudioCodec> {
    // FullBox: 4 bytes version/flags + 4 bytes entry_count, followed by first sample entry box.
    let entries = stsd.get(8..)?;
    let (fourcc, entry) = BoxIter::new(entries).next()?;
    if entry.len() < 28 {
        return None;
    }
    let channels = usize::from(u16::from_be_bytes([entry[16], entry[17]])).max(1);
    let sample_size_bits = u16::from_be_bytes([entry[18], entry[19]]);

    match fourcc {
        b"sowt" => {
            let format = match sample_size_bits {
                16 => PcmFormat::S16Le,
                24 => PcmFormat::S24Le,
                32 => PcmFormat::S32Le,
                _ => return None,
            };
            Some(Mp4AudioCodec::Pcm {
                format,
                frame_bytes: channels * format.bytes_per_sample(),
            })
        }
        b"twos" => {
            let format = match sample_size_bits {
                8 => PcmFormat::S8,
                16 => PcmFormat::S16Be,
                24 => PcmFormat::S24Be,
                32 => PcmFormat::S32Be,
                _ => return None,
            };
            Some(Mp4AudioCodec::Pcm {
                format,
                frame_bytes: channels * format.bytes_per_sample(),
            })
        }
        b"raw " => Some(Mp4AudioCodec::Pcm {
            format: PcmFormat::U8,
            frame_bytes: channels,
        }),
        b"in24" => Some(Mp4AudioCodec::Pcm {
            format: PcmFormat::S24Be,
            frame_bytes: channels * 3,
        }),
        b"in32" => Some(Mp4AudioCodec::Pcm {
            format: PcmFormat::S32Be,
            frame_bytes: channels * 4,
        }),
        b"fl32" => Some(Mp4AudioCodec::Pcm {
            format: PcmFormat::F32Be,
            frame_bytes: channels * 4,
        }),
        b"fl64" => Some(Mp4AudioCodec::Pcm {
            format: PcmFormat::F64Be,
            frame_bytes: channels * 8,
        }),
        b"fLaC" => {
            // Child `dfLa` box carries 4-byte FullBox header + 4-byte FLAC metadata block header + 34-byte STREAMINFO.
            let sub = entry.get(28..)?;
            let dfla = find_child(sub, b"dfLa")?;
            let si = dfla.get(8..42)?;
            Some(Mp4AudioCodec::Flac(parse_streaminfo(si)?))
        }
        b".mp3" => Some(Mp4AudioCodec::Mp3),
        _ => None,
    }
}

fn parse_chunk_offsets(stco: Option<&[u8]>, co64: Option<&[u8]>) -> Option<Vec<u64>> {
    if let Some(data) = stco {
        let count = u32::from_be_bytes(data.get(4..8)?.try_into().ok()?) as usize;
        let body = data.get(8..8 + count.checked_mul(4)?)?;
        return Some(
            body.as_chunks::<4>()
                .0
                .iter()
                .map(|c| u64::from(u32::from_be_bytes(*c)))
                .collect(),
        );
    }
    if let Some(data) = co64 {
        let count = u32::from_be_bytes(data.get(4..8)?.try_into().ok()?) as usize;
        let body = data.get(8..8 + count.checked_mul(8)?)?;
        return Some(
            body.as_chunks::<8>()
                .0
                .iter()
                .map(|c| u64::from_be_bytes(*c))
                .collect(),
        );
    }
    None
}

fn parse_stsz(stsz: &[u8]) -> Option<(u32, Vec<u32>)> {
    let default_size = u32::from_be_bytes(stsz.get(4..8)?.try_into().ok()?);
    let count = u32::from_be_bytes(stsz.get(8..12)?.try_into().ok()?) as usize;
    if default_size != 0 {
        return Some((default_size, Vec::new()));
    }
    let body = stsz.get(12..12 + count.checked_mul(4)?)?;
    Some((
        0,
        body.as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_be_bytes(*c))
            .collect(),
    ))
}

struct StscEntry {
    first_chunk: u32,
    samples_per_chunk: u32,
}

fn parse_stsc(stsc: &[u8]) -> Option<Vec<StscEntry>> {
    let count = u32::from_be_bytes(stsc.get(4..8)?.try_into().ok()?) as usize;
    let body = stsc.get(8..8 + count.checked_mul(12)?)?;
    Some(
        body.as_chunks::<12>()
            .0
            .iter()
            .map(|c| StscEntry {
                first_chunk: u32::from_be_bytes([c[0], c[1], c[2], c[3]]),
                samples_per_chunk: u32::from_be_bytes([c[4], c[5], c[6], c[7]]),
            })
            .collect(),
    )
}

fn samples_per_chunk_at(stsc: &[StscEntry], chunk_1based: u32) -> u32 {
    let idx = stsc.partition_point(|e| e.first_chunk <= chunk_1based);
    stsc.get(idx.saturating_sub(1))
        .map_or(1, |e| e.samples_per_chunk.max(1))
}

fn first_sample_of_chunk(stsc: &[StscEntry], chunk_0based: u32) -> usize {
    let target_1based = chunk_0based + 1;
    let mut sample = 0usize;
    for (i, entry) in stsc.iter().enumerate() {
        if entry.first_chunk >= target_1based {
            break;
        }
        let next_start = stsc
            .get(i + 1)
            .map_or(target_1based, |n| n.first_chunk.min(target_1based));
        let chunks = next_start.saturating_sub(entry.first_chunk) as usize;
        sample = sample.saturating_add(chunks.saturating_mul(entry.samples_per_chunk as usize));
    }
    sample
}

fn find_child<'a>(parent: &'a [u8], target: &[u8; 4]) -> Option<&'a [u8]> {
    BoxIter::new(parent)
        .find(|(kind, _)| *kind == target)
        .map(|(_, body)| body)
}

struct BoxIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BoxIter<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
}

impl<'a> Iterator for BoxIter<'a> {
    type Item = (&'a [u8; 4], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos + 8 > self.data.len() {
            return None;
        }
        let raw_size = u32::from_be_bytes(self.data[self.pos..self.pos + 4].try_into().ok()?);
        let kind: &'a [u8; 4] = self.data[self.pos + 4..self.pos + 8].try_into().ok()?;
        let (size, body_start) = if raw_size == 1 {
            if self.pos + 16 > self.data.len() {
                return None;
            }
            let sz = u64::from_be_bytes(self.data[self.pos + 8..self.pos + 16].try_into().ok()?);
            (usize::try_from(sz).ok()?, self.pos + 16)
        } else if raw_size == 0 {
            (self.data.len() - self.pos, self.pos + 8)
        } else {
            (raw_size as usize, self.pos + 8)
        };
        let end = self.pos.checked_add(size)?;
        if end < body_start || end > self.data.len() {
            self.pos = self.data.len();
            return None;
        }
        let body = &self.data[body_start..end];
        self.pos = end;
        Some((kind, body))
    }
}
