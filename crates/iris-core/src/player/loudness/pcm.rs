//! Pure-Rust PCM RMS accumulator and direct WAV/RF64 & AIFF/AIFC loudness scanner.
//!
//! Reads only small bounded probe windows directly from disk (zero `libmpv`
//! startup, zero resampling, zero temporary files).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use iris_base::rt::CancelToken;

use super::{CURVE_POINTS, record_bucket};
use crate::audio_container::read_up_to;

const MAX_CHUNKS: usize = 256;
const FULL_SCAN_MAX_BYTES: u64 = 256 * 1024;
const PROBE_WINDOW_FRAMES: usize = 512;
const MAX_PROBE_READ_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PcmFormat {
    U8,
    S8,
    S16Le,
    S16Be,
    S24Le,
    S24Be,
    S32Le,
    S32Be,
    F32Le,
    F32Be,
    F64Le,
    F64Be,
}

impl PcmFormat {
    pub(super) const fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 | Self::S8 => 1,
            Self::S16Le | Self::S16Be => 2,
            Self::S24Le | Self::S24Be => 3,
            Self::S32Le | Self::S32Be | Self::F32Le | Self::F32Be => 4,
            Self::F64Le | Self::F64Be => 8,
        }
    }
}

/// Sums squares of complete PCM samples. Signed and unsigned integers are
/// normalized by their full-scale magnitude. Ignore non-finite float samples
/// and cap finite ones at ±2 to limit the influence of overshoot.
pub(super) fn pcm_energy(bytes: &[u8], format: PcmFormat) -> (f64, u64) {
    fn integer<const N: usize>(bytes: &[u8], decode: impl Fn(&[u8; N]) -> f64) -> (f64, u64) {
        let chunks = bytes.as_chunks::<N>().0;
        let scale = (1_u64 << (8 * N - 1)) as f64;
        let mut sum = 0.;
        let mut count = 0_u64;
        for b in chunks {
            let value = decode(b) / scale;
            sum += value * value;
            count += 1;
        }
        (sum, count)
    }

    fn float<const N: usize>(bytes: &[u8], decode: impl Fn(&[u8; N]) -> f64) -> (f64, u64) {
        let mut sum = 0_f64;
        let mut count = 0_u64;
        for b in bytes.as_chunks::<N>().0 {
            let value = decode(b);
            if value.is_finite() {
                let v = value.clamp(-2., 2.);
                sum += v * v;
                count += 1;
            }
        }
        (sum, count)
    }

    match format {
        PcmFormat::U8 => integer(bytes, |&[b]| f64::from(b) - 128.),
        PcmFormat::S8 => integer(bytes, |&[b]| f64::from(b as i8)),
        PcmFormat::S16Le => integer(bytes, |b| f64::from(i16::from_le_bytes(*b))),
        PcmFormat::S16Be => integer(bytes, |b| f64::from(i16::from_be_bytes(*b))),
        PcmFormat::S24Le => integer(bytes, |&[a, b, c]| {
            f64::from(i32::from_le_bytes([0, a, b, c]) >> 8)
        }),
        PcmFormat::S24Be => integer(bytes, |&[a, b, c]| {
            f64::from(i32::from_be_bytes([a, b, c, 0]) >> 8)
        }),
        PcmFormat::S32Le => integer(bytes, |b| f64::from(i32::from_le_bytes(*b))),
        PcmFormat::S32Be => integer(bytes, |b| f64::from(i32::from_be_bytes(*b))),
        PcmFormat::F32Le => float(bytes, |b| f64::from(f32::from_le_bytes(*b))),
        PcmFormat::F32Be => float(bytes, |b| f64::from(f32::from_be_bytes(*b))),
        PcmFormat::F64Le => float(bytes, |b| f64::from_le_bytes(*b)),
        PcmFormat::F64Be => float(bytes, |b| f64::from_be_bytes(*b)),
    }
}

/// Computes normalized RMS for tightly-packed PCM bytes.
pub(super) fn pcm_rms(bytes: &[u8], format: PcmFormat) -> Option<f32> {
    let (sum, count) = pcm_energy(bytes, format);
    (count > 0).then(|| (sum / count as f64).sqrt() as f32)
}

struct PcmSpan {
    format: PcmFormat,
    channels: u16,
    sample_rate: u32,
    data_offset: u64,
    data_bytes: u64,
}

/// Scans a WAV/RF64 or AIFF/AIFC PCM file directly without spawning `libmpv`.
/// Returns `None` if the header is not recognized or uses a compressed codec.
pub(super) fn scan_wav_or_aiff(
    file: &mut File,
    file_len: u64,
    duration: f64,
    cancel: &CancelToken,
) -> Option<Vec<(f64, u64)>> {
    let mut head = [0u8; 12];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut head).ok()?;
    let span = match (&head[0..4], &head[8..12]) {
        (b"RIFF" | b"RF64", b"WAVE") => parse_wav(file, file_len, &head[0..4] == b"RF64")?,
        (b"FORM", b"AIFF" | b"AIFC") => parse_aiff(file, file_len, &head[8..12] == b"AIFC")?,
        _ => return None,
    };
    scan_pcm_span(file, &span, duration, cancel)
}

fn scan_pcm_span(
    file: &mut File,
    span: &PcmSpan,
    duration: f64,
    cancel: &CancelToken,
) -> Option<Vec<(f64, u64)>> {
    let frame_bytes = usize::from(span.channels).checked_mul(span.format.bytes_per_sample())?;
    if frame_bytes == 0 || span.sample_rate == 0 || span.data_bytes < frame_bytes as u64 {
        return None;
    }
    let total_frames = span.data_bytes / frame_bytes as u64;
    if total_frames == 0 {
        return None;
    }
    let effective_dur = (total_frames as f64 / f64::from(span.sample_rate)).max(duration);
    let mut energy = vec![(0_f64, 0_u64); CURVE_POINTS];

    if span.data_bytes <= FULL_SCAN_MAX_BYTES {
        file.seek(SeekFrom::Start(span.data_offset)).ok()?;
        let mut buf = vec![0u8; span.data_bytes as usize];
        file.read_exact(&mut buf).ok()?;
        let frames_per_bucket = (total_frames as usize / CURVE_POINTS).max(1);
        for bucket in 0..CURVE_POINTS {
            if cancel.is_cancelled() {
                return None;
            }
            let f0 = ((bucket as u64 * total_frames) / CURVE_POINTS as u64) as usize;
            let f1 = (((bucket + 1) as u64 * total_frames) / CURVE_POINTS as u64)
                .max(f0 as u64 + frames_per_bucket.min(1) as u64)
                .min(total_frames) as usize;
            let b0 = f0 * frame_bytes;
            let b1 = (f1 * frame_bytes).min(buf.len());
            if b1 > b0
                && let Some(rms) = pcm_rms(&buf[b0..b1], span.format)
            {
                let pos = (bucket as f64 + 0.5) * effective_dur / CURVE_POINTS as f64;
                record_bucket(&mut energy, pos, effective_dur, rms);
            }
        }
        return Some(energy);
    }

    // Directly probe all 256 buckets with tiny fixed-size windows (~128–256 KiB total read).
    let win_frames = PROBE_WINDOW_FRAMES
        .min((MAX_PROBE_READ_BYTES / frame_bytes).max(1))
        .min(total_frames as usize);
    let win_bytes = win_frames * frame_bytes;
    let mut buf = vec![0u8; win_bytes];
    for bucket in 0..CURVE_POINTS {
        if cancel.is_cancelled() {
            return None;
        }
        let center_frame =
            (((bucket as f64 + 0.5) / CURVE_POINTS as f64) * total_frames as f64).floor() as u64;
        let start_frame = center_frame
            .saturating_sub((win_frames / 2) as u64)
            .min(total_frames.saturating_sub(win_frames as u64));
        let byte_off = span
            .data_offset
            .checked_add(start_frame.checked_mul(frame_bytes as u64)?)?;
        file.seek(SeekFrom::Start(byte_off)).ok()?;
        let read = read_up_to(file, &mut buf)?;
        let aligned = read - (read % frame_bytes);
        if aligned >= frame_bytes
            && let Some(rms) = pcm_rms(&buf[..aligned], span.format)
        {
            let pos = (start_frame as f64 + (aligned / frame_bytes) as f64 * 0.5)
                / f64::from(span.sample_rate);
            record_bucket(&mut energy, pos, effective_dur, rms);
        }
    }
    Some(energy)
}

fn parse_wav(file: &mut File, file_len: u64, is_rf64: bool) -> Option<PcmSpan> {
    let mut pos = 12_u64;
    let mut format = None;
    let mut channels = 0_u16;
    let mut sample_rate = 0_u32;
    let mut data_offset = None;
    let mut data_bytes = 0_u64;
    let mut rf64_data_size = None;

    for _ in 0..MAX_CHUNKS {
        if pos.saturating_add(8) > file_len {
            break;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let id = &hdr[0..4];
        let mut size = u64::from(u32::from_le_bytes(hdr[4..8].try_into().ok()?));
        let body = pos + 8;

        if id == b"ds64" && is_rf64 && size >= 24 {
            let mut ds = [0u8; 24];
            file.read_exact(&mut ds).ok()?;
            rf64_data_size = Some(u64::from_le_bytes(ds[8..16].try_into().ok()?));
        } else if id == b"fmt " && (16..=1024).contains(&size) {
            let mut fmt = vec![0u8; size as usize];
            file.read_exact(&mut fmt).ok()?;
            let mut tag = u16::from_le_bytes([fmt[0], fmt[1]]);
            channels = u16::from_le_bytes([fmt[2], fmt[3]]);
            sample_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
            let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
            if tag == 0xFFFE && fmt.len() >= 40 {
                // WAVE_FORMAT_EXTENSIBLE: first 2 bytes of SubFormat GUID carry PCM/float tag.
                tag = u16::from_le_bytes([fmt[24], fmt[25]]);
            }
            format = match (tag, bits) {
                (1, 8) => Some(PcmFormat::U8),
                (1, 16) => Some(PcmFormat::S16Le),
                (1, 24) => Some(PcmFormat::S24Le),
                (1, 32) => Some(PcmFormat::S32Le),
                (3, 32) => Some(PcmFormat::F32Le),
                (3, 64) => Some(PcmFormat::F64Le),
                _ => return None,
            };
        } else if id == b"data" {
            if size == u64::from(u32::MAX)
                && let Some(sz64) = rf64_data_size
            {
                size = sz64;
            }
            data_offset = Some(body);
            data_bytes = size.min(file_len.saturating_sub(body));
            if format.is_some() {
                break;
            }
        }

        let padded = size.saturating_add(size & 1);
        pos = body.checked_add(padded)?;
    }

    Some(PcmSpan {
        format: format?,
        channels,
        sample_rate,
        data_offset: data_offset?,
        data_bytes,
    })
}

fn parse_aiff(file: &mut File, file_len: u64, is_aifc: bool) -> Option<PcmSpan> {
    let mut pos = 12_u64;
    let mut format = None;
    let mut channels = 0_u16;
    let mut sample_rate = 0_u32;
    let mut data_offset = None;
    let mut data_bytes = 0_u64;

    for _ in 0..MAX_CHUNKS {
        if pos.saturating_add(8) > file_len {
            break;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let id = &hdr[0..4];
        let size = u64::from(u32::from_be_bytes(hdr[4..8].try_into().ok()?));
        let body = pos + 8;

        if id == b"COMM" && (18..=512).contains(&size) {
            let mut comm = vec![0u8; size as usize];
            file.read_exact(&mut comm).ok()?;
            channels = u16::from_be_bytes([comm[0], comm[1]]);
            let bits = u16::from_be_bytes([comm[6], comm[7]]);
            sample_rate = parse_ieee80_be(&comm[8..18])?.round() as u32;
            let comp = if is_aifc && comm.len() >= 22 {
                &comm[18..22]
            } else {
                b"NONE"
            };
            format = match (comp, bits) {
                (b"NONE" | b"twos", 8) => Some(PcmFormat::S8),
                (b"NONE" | b"twos", 16) => Some(PcmFormat::S16Be),
                (b"NONE" | b"twos", 24) => Some(PcmFormat::S24Be),
                (b"NONE" | b"twos", 32) => Some(PcmFormat::S32Be),
                (b"sowt", 16) => Some(PcmFormat::S16Le),
                (b"sowt", 24) => Some(PcmFormat::S24Le),
                (b"sowt", 32) => Some(PcmFormat::S32Le),
                (b"fl32" | b"FL32", 32) => Some(PcmFormat::F32Be),
                (b"fl64" | b"FL64", 64) => Some(PcmFormat::F64Be),
                _ => return None,
            };
        } else if id == b"SSND" && size >= 8 {
            let mut ssnd = [0u8; 8];
            file.read_exact(&mut ssnd).ok()?;
            let offset = u64::from(u32::from_be_bytes(ssnd[0..4].try_into().ok()?));
            let start = body.checked_add(8)?.checked_add(offset)?;
            data_offset = Some(start);
            data_bytes = size
                .saturating_sub(8 + offset)
                .min(file_len.saturating_sub(start));
            if format.is_some() {
                break;
            }
        }

        let padded = size.saturating_add(size & 1);
        pos = body.checked_add(padded)?;
    }

    Some(PcmSpan {
        format: format?,
        channels,
        sample_rate,
        data_offset: data_offset?,
        data_bytes,
    })
}

fn parse_ieee80_be(bytes: &[u8]) -> Option<f64> {
    if bytes.len() < 10 {
        return None;
    }
    let exp = u16::from_be_bytes([bytes[0], bytes[1]]) & 0x7FFF;
    let mantissa = u64::from_be_bytes(bytes[2..10].try_into().ok()?);
    if exp == 0 && mantissa == 0 {
        return Some(0.);
    }
    if exp == 0x7FFF {
        return None;
    }
    let value = (mantissa as f64) * 2_f64.powi(i32::from(exp) - 16383 - 63);
    (value.is_finite() && value > 0.).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::{PcmFormat::*, pcm_energy};

    #[test]
    fn integer_energy_uses_full_scale_and_ignores_incomplete_samples() {
        assert_eq!(pcm_energy(&[0, 128, 192], U8), (1.25, 3));
        assert_eq!(pcm_energy(&[128, 0, 64], S8), (1.25, 3));
        for (width, le, be) in [(2, S16Le, S16Be), (3, S24Le, S24Be), (4, S32Le, S32Be)] {
            // -1, +0.5, then one byte short of a third sample.
            let mut data = vec![0; 3 * width - 1];
            data[width - 1] = 0x80;
            data[2 * width - 1] = 0x40;
            assert_eq!(pcm_energy(&data, le), (1.25, 2));
            for chunk in data.chunks_exact_mut(width) {
                chunk.reverse();
            }
            assert_eq!(pcm_energy(&data, be), (1.25, 2));
        }
    }

    #[test]
    fn float_energy_counts_only_finite_samples_and_caps_overshoot() {
        let samples = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -3., 0.5, 3.];
        for (format, data) in [
            (F32Le, samples.map(|v| (v as f32).to_le_bytes()).concat()),
            (F32Be, samples.map(|v| (v as f32).to_be_bytes()).concat()),
            (F64Le, samples.map(f64::to_le_bytes).concat()),
            (F64Be, samples.map(f64::to_be_bytes).concat()),
        ] {
            assert_eq!(pcm_energy(&data, format), (8.25, 3));
        }
    }
}
