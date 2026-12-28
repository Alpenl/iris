//! Pure-Rust RFC 9639 FLAC frame decoder and direct sparse loudness scanner.
//!
//! Decodes individual FLAC frames (`CONSTANT`, `VERBATIM`, `FIXED 0..4`,
//! `LPC 1..32`, Rice/Rice2 residuals, independent/side/mid-side stereo,
//! 4–32 bit depth) directly from `SEEKTABLE` or CRC-8-verified frame sync
//! scans—bypassing `libmpv` completely with zero temporary files and ~1 MiB I/O
//! even on 2-hour 600+ MiB lossless albums.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use iris_base::rt::CancelToken;

use super::{CURVE_POINTS, record_bucket, sparse_probe_count};
use crate::audio_container::read_up_to;

const MAX_METADATA_BLOCKS: usize = 128;
const MAX_SEEKPOINTS: usize = 8_192;
const INITIAL_FRAME_READ_BYTES: usize = 16 * 1024;
const MAX_FRAME_READ_BYTES: usize = 96 * 1024;
const MAX_BLOCK_SAMPLES: usize = 65_536;
const MAX_CHANNELS: usize = 8;

#[derive(Clone, Debug)]
pub(super) struct FlacStreamInfo {
    pub(super) min_block_size: u16,
    pub(super) max_block_size: u16,
    pub(super) sample_rate: u32,
    pub(super) channels: u8,
    pub(super) bits_per_sample: u8,
    pub(super) total_samples: u64,
}

#[derive(Clone, Copy)]
struct SeekPoint {
    sample: u64,
    offset: u64,
}

/// Parses a 34-byte FLAC `STREAMINFO` payload (usable both from native `.flac`
/// files and from Matroska/MP4 `CodecPrivate`).
pub(super) fn parse_streaminfo(data: &[u8]) -> Option<FlacStreamInfo> {
    if data.len() < 34 {
        return None;
    }
    let min_block_size = u16::from_be_bytes([data[0], data[1]]);
    let max_block_size = u16::from_be_bytes([data[2], data[3]]);
    let packed = u64::from_be_bytes(data[10..18].try_into().ok()?);
    let sample_rate = ((packed >> 44) & 0xF_FFFF) as u32;
    let channels = (((packed >> 41) & 0x7) as u8) + 1;
    let bits_per_sample = (((packed >> 36) & 0x1F) as u8) + 1;
    let total_samples = packed & 0xF_FFFF_FFFF;
    if sample_rate == 0 || channels == 0 || channels as usize > MAX_CHANNELS || bits_per_sample < 4
    {
        return None;
    }
    Some(FlacStreamInfo {
        min_block_size,
        max_block_size,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
    })
}

/// Scans a native `.flac` file directly via `SEEKTABLE` or byte-offset sync
/// probes. Returns `None` if not a valid FLAC file or if decoding fails.
pub(super) fn scan_flac_file(
    file: &mut File,
    file_len: u64,
    duration: f64,
    cancel: &CancelToken,
) -> Option<Vec<(f64, u64)>> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    if &magic != b"fLaC" {
        return None;
    }

    let mut info: Option<FlacStreamInfo> = None;
    let mut seekpoints = Vec::new();
    let mut pos = 4_u64;

    for _ in 0..MAX_METADATA_BLOCKS {
        if pos + 4 > file_len {
            return None;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 4];
        file.read_exact(&mut hdr).ok()?;
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        let len = u64::from(u32::from_be_bytes([0, hdr[1], hdr[2], hdr[3]]));
        let body_pos = pos + 4;
        if body_pos.checked_add(len)? > file_len {
            return None;
        }

        if block_type == 0 && len >= 34 {
            let mut raw = [0u8; 34];
            file.read_exact(&mut raw).ok()?;
            info = parse_streaminfo(&raw);
        } else if block_type == 3 && len >= 18 && len <= (MAX_SEEKPOINTS * 18) as u64 {
            let mut raw = vec![0u8; len as usize];
            file.read_exact(&mut raw).ok()?;
            for entry in raw.as_chunks::<18>().0 {
                let sample = u64::from_be_bytes(entry[0..8].try_into().ok()?);
                let offset = u64::from_be_bytes(entry[8..16].try_into().ok()?);
                if sample != u64::MAX {
                    seekpoints.push(SeekPoint { sample, offset });
                }
            }
        }

        pos = body_pos + len;
        if is_last {
            break;
        }
    }

    let info = info?;
    let audio_start = pos;
    let audio_len = file_len.checked_sub(audio_start)?;
    if audio_len < 16 {
        return None;
    }

    let total_samples = if info.total_samples > 0 {
        info.total_samples
    } else {
        (duration * f64::from(info.sample_rate)).round() as u64
    };
    if total_samples == 0 {
        return None;
    }
    let effective_dur = (total_samples as f64 / f64::from(info.sample_rate)).max(duration);

    let probes = if duration < 60. {
        (duration as usize * 2).clamp(32, 96)
    } else {
        sparse_probe_count(duration)
    };
    let mut energy = vec![(0_f64, 0_u64); CURVE_POINTS];
    let mut buf = vec![0u8; MAX_FRAME_READ_BYTES];
    let mut scratch = FlacScratch::default();
    let mut hits = 0usize;

    for i in 0..probes {
        if cancel.is_cancelled() {
            return None;
        }
        let frac = (i as f64 + 0.5) / probes as f64;
        let target_sample = (frac * total_samples as f64) as u64;
        let est_off = estimate_flac_offset(&seekpoints, target_sample, total_samples, audio_len);
        let read_off = audio_start.saturating_add(est_off);
        if read_off >= file_len {
            continue;
        }
        file.seek(SeekFrom::Start(read_off)).ok()?;
        let n = read_up_to(file, &mut buf[..INITIAL_FRAME_READ_BYTES])?;
        if n < 16 {
            continue;
        }
        let decoded = find_and_decode_flac_frame(&buf[..n], &info, &mut scratch).or_else(|| {
            if n < INITIAL_FRAME_READ_BYTES {
                return None;
            }
            let extra = read_up_to(file, &mut buf[n..MAX_FRAME_READ_BYTES])?;
            find_and_decode_flac_frame(&buf[..n + extra], &info, &mut scratch)
        });
        if let Some((sample_pos, rms)) = decoded {
            let secs = sample_pos as f64 / f64::from(info.sample_rate);
            record_bucket(&mut energy, secs, effective_dur, rms);
            hits += 1;
        }
    }

    (hits >= (probes / 2).max(1)).then_some(energy)
}

/// Decodes a single standalone FLAC frame packet (e.g. from Matroska `A_FLAC`
/// or MP4 `fLaC`) and returns its normalized RMS.
pub(super) fn decode_flac_packet_rms(packet: &[u8], info: &FlacStreamInfo) -> Option<f32> {
    let mut scratch = FlacScratch::default();
    decode_flac_frame_at(packet, info, &mut scratch).map(|(_, rms)| rms)
}

fn estimate_flac_offset(
    seekpoints: &[SeekPoint],
    target_sample: u64,
    total_samples: u64,
    audio_len: u64,
) -> u64 {
    if !seekpoints.is_empty() {
        let idx = seekpoints.partition_point(|sp| sp.sample <= target_sample);
        if idx == 0 {
            return seekpoints[0].offset;
        }
        let left = seekpoints[idx - 1];
        if idx < seekpoints.len() {
            let right = seekpoints[idx];
            if right.sample > left.sample && right.offset >= left.offset {
                let frac =
                    (target_sample - left.sample) as f64 / (right.sample - left.sample) as f64;
                return left.offset + ((right.offset - left.offset) as f64 * frac) as u64;
            }
        }
        return left.offset;
    }
    ((target_sample as f64 / total_samples as f64) * audio_len as f64) as u64
}

#[derive(Default)]
struct FlacScratch {
    channels: Vec<Vec<i64>>,
}

fn find_and_decode_flac_frame(
    buf: &[u8],
    info: &FlacStreamInfo,
    scratch: &mut FlacScratch,
) -> Option<(u64, f32)> {
    let limit = buf.len().saturating_sub(14);
    let mut i = 0;
    while i < limit {
        if buf[i] == 0xFF
            && (buf[i + 1] & 0xFE) == 0xF8
            && let Some(res) = decode_flac_frame_at(&buf[i..], info, scratch)
        {
            return Some(res);
        }
        i += 1;
    }
    None
}

fn decode_flac_frame_at(
    data: &[u8],
    info: &FlacStreamInfo,
    scratch: &mut FlacScratch,
) -> Option<(u64, f32)> {
    if data.len() < 12 || data[0] != 0xFF || (data[1] & 0xFE) != 0xF8 {
        return None;
    }
    let variable_block = (data[1] & 1) != 0;
    let bs_code = data[2] >> 4;
    let sr_code = data[2] & 0x0F;
    let ch_code = data[3] >> 4;
    let bps_code = (data[3] >> 1) & 0x07;
    if (data[3] & 1) != 0 || bs_code == 0 || sr_code == 0x0F || ch_code > 10 || bps_code == 3 {
        return None;
    }

    let channels = match ch_code {
        0..=7 => ch_code + 1,
        8..=10 => 2,
        _ => return None,
    };
    if channels != info.channels {
        return None;
    }

    let bps = match bps_code {
        0 => info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return None,
    };
    if !(4..=32).contains(&bps) {
        return None;
    }

    let mut cursor = 4usize;
    let coded_num = decode_utf8_uint(data, &mut cursor)?;

    let block_size = match bs_code {
        1 => 192usize,
        2..=5 => 576usize << (bs_code - 2),
        6 => {
            let v = *data.get(cursor)? as usize + 1;
            cursor += 1;
            v
        }
        7 => {
            let hi = *data.get(cursor)? as usize;
            let lo = *data.get(cursor + 1)? as usize;
            cursor += 2;
            ((hi << 8) | lo) + 1
        }
        8..=15 => 256usize << (bs_code - 8),
        _ => return None,
    };
    if block_size == 0 || block_size > MAX_BLOCK_SAMPLES {
        return None;
    }

    let sample_rate = match sr_code {
        0 => info.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => {
            let v = u32::from(*data.get(cursor)?) * 1_000;
            cursor += 1;
            v
        }
        13 => {
            let v = u32::from(u16::from_be_bytes([
                *data.get(cursor)?,
                *data.get(cursor + 1)?,
            ]));
            cursor += 2;
            v
        }
        14 => {
            let v = u32::from(u16::from_be_bytes([
                *data.get(cursor)?,
                *data.get(cursor + 1)?,
            ])) * 10;
            cursor += 2;
            v
        }
        _ => return None,
    };
    if sample_rate != info.sample_rate {
        return None;
    }

    // Validate RFC 9639 CRC-8 over header bytes [0..cursor].
    let expected_crc8 = *data.get(cursor)?;
    if flac_crc8(&data[..cursor]) != expected_crc8 {
        return None;
    }
    cursor += 1;

    let sample_pos = if variable_block {
        coded_num
    } else {
        let fixed_bs = if info.min_block_size == info.max_block_size && info.min_block_size > 0 {
            u64::from(info.min_block_size)
        } else {
            block_size as u64
        };
        coded_num.saturating_mul(fixed_bs)
    };

    let ch_count = usize::from(channels);
    if scratch.channels.len() < ch_count {
        scratch.channels.resize_with(ch_count, Vec::new);
    }

    let mut br = BitReader::new(&data[cursor..]);
    for (ch, out) in scratch.channels.iter_mut().enumerate().take(ch_count) {
        let side_extra = matches!((ch_code, ch), (8, 1) | (9, 0) | (10, 1));
        let sub_bps = bps + u8::from(side_extra);
        out.clear();
        out.resize(block_size, 0);
        decode_subframe(&mut br, out, sub_bps)?;
    }

    // Undo stereo decorrelation (left-side, right-side, mid-side).
    if ch_count == 2 {
        let (left_slice, right_slice) = scratch.channels.split_at_mut(1);
        let left = &mut left_slice[0][..block_size];
        let right = &mut right_slice[0][..block_size];
        match ch_code {
            8 => {
                // left-side: right = left - side
                for (l, r) in left.iter().zip(right.iter_mut()) {
                    *r = l.wrapping_sub(*r);
                }
            }
            9 => {
                // right-side: left = side + right
                for (l, r) in left.iter_mut().zip(right.iter()) {
                    *l = l.wrapping_add(*r);
                }
            }
            10 => {
                // mid-side
                for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                    let side = *r;
                    let mid = (*l << 1) | (side & 1);
                    *l = mid.wrapping_add(side) >> 1;
                    *r = mid.wrapping_sub(side) >> 1;
                }
            }
            _ => {}
        }
    }

    let scale = (1_u64 << (bps - 1)) as f64;
    let mut sum = 0_f64;
    let mut count = 0_u64;
    for ch in &scratch.channels[..ch_count] {
        for &s in &ch[..block_size] {
            let v = (s as f64) / scale;
            sum += v * v;
            count += 1;
        }
    }
    let rms = (sum / count.max(1) as f64).sqrt() as f32;
    Some((sample_pos, rms))
}

fn decode_subframe(br: &mut BitReader<'_>, out: &mut [i64], mut bps: u8) -> Option<()> {
    if br.read_bits(1)? != 0 {
        return None;
    }
    let sf_type = br.read_bits(6)? as u8;
    let mut wasted = 0u32;
    if br.read_bits(1)? != 0 {
        wasted = br.read_unary()? + 1;
        if wasted >= u32::from(bps) {
            return None;
        }
        bps -= wasted as u8;
    }

    match sf_type {
        0 => {
            // CONSTANT
            let val = br.read_signed(bps)?;
            out.fill(val);
        }
        1 => {
            // VERBATIM
            for slot in out.iter_mut() {
                *slot = br.read_signed(bps)?;
            }
        }
        8..=12 => {
            // FIXED predictor (order 0..=4)
            let order = usize::from(sf_type - 8);
            if order > out.len() {
                return None;
            }
            for slot in &mut out[..order] {
                *slot = br.read_signed(bps)?;
            }
            decode_residual(br, out, order)?;
            restore_fixed(out, order);
        }
        32..=63 => {
            // LPC predictor (order 1..=32)
            let order = usize::from(sf_type - 32) + 1;
            if order > out.len() {
                return None;
            }
            for slot in &mut out[..order] {
                *slot = br.read_signed(bps)?;
            }
            let precision = (br.read_bits(4)? as u8) + 1;
            if precision == 16 {
                return None;
            }
            let shift = br.read_signed(5)?;
            if shift < 0 {
                return None;
            }
            let mut coeffs = [0_i64; 32];
            for coeff in &mut coeffs[..order] {
                *coeff = br.read_signed(precision)?;
            }
            decode_residual(br, out, order)?;
            restore_lpc(out, &coeffs[..order], shift as u32);
        }
        _ => return None,
    }

    if wasted > 0 {
        for slot in out.iter_mut() {
            *slot = slot.wrapping_shl(wasted);
        }
    }
    Some(())
}

fn decode_residual(br: &mut BitReader<'_>, out: &mut [i64], order: usize) -> Option<()> {
    let method = br.read_bits(2)?;
    let (param_bits, escape_code) = match method {
        0 => (4u8, 15u32),
        1 => (5u8, 31u32),
        _ => return None,
    };
    let part_order = br.read_bits(4)? as u32;
    let partitions = 1usize.checked_shl(part_order)?;
    let block_size = out.len();
    if !block_size.is_multiple_of(partitions) {
        return None;
    }
    let part_len = block_size / partitions;
    if part_len < order {
        return None;
    }

    let mut idx = order;
    for p in 0..partitions {
        let count = if p == 0 { part_len - order } else { part_len };
        let param = br.read_bits(param_bits)? as u32;
        if param == escape_code {
            let bits = br.read_bits(5)? as u8;
            if bits == 0 {
                for slot in &mut out[idx..idx + count] {
                    *slot = 0;
                }
            } else {
                for slot in &mut out[idx..idx + count] {
                    *slot = br.read_signed(bits)?;
                }
            }
        } else {
            for slot in &mut out[idx..idx + count] {
                let q = br.read_unary()?;
                let r = if param > 0 {
                    br.read_bits(param as u8)? as u32
                } else {
                    0
                };
                let folded = u64::from(q).checked_shl(param)? | u64::from(r);
                let signed = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                *slot = signed;
            }
        }
        idx += count;
    }
    Some(())
}

fn restore_fixed(out: &mut [i64], order: usize) {
    match order {
        0 => {}
        1 => {
            for i in 1..out.len() {
                out[i] = out[i].wrapping_add(out[i - 1]);
            }
        }
        2 => {
            for i in 2..out.len() {
                let pred = 2_i64.wrapping_mul(out[i - 1]).wrapping_sub(out[i - 2]);
                out[i] = out[i].wrapping_add(pred);
            }
        }
        3 => {
            for i in 3..out.len() {
                let pred = 3_i64
                    .wrapping_mul(out[i - 1])
                    .wrapping_sub(3_i64.wrapping_mul(out[i - 2]))
                    .wrapping_add(out[i - 3]);
                out[i] = out[i].wrapping_add(pred);
            }
        }
        4 => {
            for i in 4..out.len() {
                let pred = 4_i64
                    .wrapping_mul(out[i - 1])
                    .wrapping_sub(6_i64.wrapping_mul(out[i - 2]))
                    .wrapping_add(4_i64.wrapping_mul(out[i - 3]))
                    .wrapping_sub(out[i - 4]);
                out[i] = out[i].wrapping_add(pred);
            }
        }
        _ => {}
    }
}

fn restore_lpc(out: &mut [i64], coeffs: &[i64], shift: u32) {
    let order = coeffs.len();
    for i in order..out.len() {
        let mut acc = 0_i128;
        for (k, &c) in coeffs.iter().enumerate() {
            acc += i128::from(c) * i128::from(out[i - 1 - k]);
        }
        out[i] = out[i].wrapping_add((acc >> shift) as i64);
    }
}

fn decode_utf8_uint(data: &[u8], cursor: &mut usize) -> Option<u64> {
    let first = *data.get(*cursor)?;
    *cursor += 1;
    if first < 0x80 {
        return Some(u64::from(first));
    }
    let ones = first.leading_ones() as usize;
    if !(2..=7).contains(&ones) {
        return None;
    }
    let mask = if ones == 7 {
        0
    } else {
        (1u8 << (7 - ones)) - 1
    };
    let mut val = u64::from(first & mask);
    for _ in 1..ones {
        let b = *data.get(*cursor)?;
        if (b & 0xC0) != 0x80 {
            return None;
        }
        *cursor += 1;
        val = (val << 6) | u64::from(b & 0x3F);
    }
    Some(val)
}

fn flac_crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    buf: u64,
    bits: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn refill(&mut self) {
        while self.bits <= 56 && self.byte_pos < self.data.len() {
            self.buf = (self.buf << 8) | u64::from(self.data[self.byte_pos]);
            self.byte_pos += 1;
            self.bits += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> Option<u64> {
        if n == 0 {
            return Some(0);
        }
        if self.bits < n {
            self.refill();
            if self.bits < n {
                return None;
            }
        }
        self.bits -= n;
        let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
        Some((self.buf >> self.bits) & mask)
    }

    #[inline]
    fn read_signed(&mut self, n: u8) -> Option<i64> {
        let raw = self.read_bits(n)?;
        let shift = 64 - n;
        Some(((raw << shift) as i64) >> shift)
    }

    #[inline]
    fn read_unary(&mut self) -> Option<u32> {
        let mut count = 0_u32;
        loop {
            if self.bits == 0 {
                self.refill();
                if self.bits == 0 {
                    return None;
                }
            }
            let aligned = self.buf << (64 - self.bits);
            let zeros = aligned.leading_zeros().min(u32::from(self.bits));
            count = count.checked_add(zeros)?;
            if zeros < u32::from(self.bits) {
                self.bits -= zeros as u8 + 1;
                return Some(count);
            }
            self.bits = 0;
            if count > 1_048_576 {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FlacScratch, FlacStreamInfo, decode_flac_frame_at, flac_crc8};

    #[test]
    fn decodes_32bit_stereo_mid_side_33bit_side_subframe_without_i32_truncation() {
        // Construct an RFC 9639 32-bit stereo mid-side frame (`ch_code = 10`, `bps = 32`,
        // `block_size = 4`, `sample_rate = 48_000`) where `L = i32::MAX` and `R = i32::MIN`,
        // requiring `mid = -1` (32-bit) and `side = +4_294_967_295` (33-bit signed!).
        let info = FlacStreamInfo {
            min_block_size: 4,
            max_block_size: 4,
            sample_rate: 48_000,
            channels: 2,
            bits_per_sample: 32,
            total_samples: 4,
        };
        let mut frame = vec![
            0xFF, 0xF8, // fixed-block sync
            0x6A, // bs_code=6 (8-bit block_size-1), sr_code=10 (48kHz)
            0xAE, // ch_code=10 (mid-side), bps_code=7 (32-bit)
            0x00, // frame 0
            0x03, // block_size = 4
        ];
        let crc = flac_crc8(&frame);
        frame.push(crc);

        // Subframe 0 (mid, 32-bit CONSTANT = -1): header 0x00 + 0xFFFF_FFFF
        frame.push(0x00);
        frame.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);

        // Subframe 1 (side, 33-bit CONSTANT = +4_294_967_295 = 0b0_1111...1111):
        // header 0x00 + 33 bits (MSB 0 followed by 32 ones, 7 zero pad bits)
        frame.push(0x00);
        frame.extend_from_slice(&[0x7F, 0xFF, 0xFF, 0xFF, 0x80]);

        // Trailing CRC-16 placeholder bytes so frame >= 12 bytes
        frame.extend_from_slice(&[0x00, 0x00]);

        let mut scratch = FlacScratch::default();
        let (pos, rms) =
            decode_flac_frame_at(&frame, &info, &mut scratch).expect("valid 32-bit mid-side frame");
        assert_eq!(pos, 0);
        assert_eq!(&scratch.channels[0][..4], &[i64::from(i32::MAX); 4]);
        assert_eq!(&scratch.channels[1][..4], &[i64::from(i32::MIN); 4]);
        assert!(
            (rms - 1.0).abs() < 1e-6,
            "expected full-scale RMS ~1.0, got {rms}"
        );
    }
}
