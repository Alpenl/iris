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
const PCM_WINDOW_FRAMES: usize = 512;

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
    // Sample indices are spread over the playback timeline. Even a complete
    // audio track can end before the video. Allow sub-bucket rounding only.
    if (stbl.duration_secs - duration).abs() >= duration / CURVE_POINTS as f64 {
        return None;
    }
    let codec = parse_audio_stsd(stbl.stsd)?;
    let chunk_offsets = parse_chunk_offsets(stbl.stco, stbl.co64)?;
    let sizes = parse_stsz(stbl.stsz)?;
    let runs = parse_stsc(stbl.stsc, chunk_offsets.len(), sizes.count)?;
    let probes = if duration < 60. {
        (duration as usize * 2).clamp(32, 96)
    } else {
        sparse_probe_count(duration)
    }
    .min(sizes.count);

    let mut energy = vec![(0_f64, 0_u64); CURVE_POINTS];
    let mut buf = Vec::with_capacity(MAX_SAMPLE_READ_BYTES);
    let mut hits = 0usize;

    // A chunk may hold an entire track, or just a few frames interleaved
    // with another track. Probe by sample and stay inside its owning chunk.
    for i in 0..probes {
        if cancel.is_cancelled() {
            return None;
        }
        let frac = (i as f64 + 0.5) / probes as f64;
        let sample = (frac * sizes.count as f64) as usize;
        let run = &runs[runs.partition_point(|run| run.first_sample <= sample) - 1];
        let relative = sample - run.first_sample;
        let chunk = run.first_chunk + relative / run.samples_per_chunk;
        let first = sample - relative % run.samples_per_chunk;
        let (start, count) = match &codec {
            Mp4AudioCodec::Pcm { frame_bytes, .. } => {
                if sizes.default_size != *frame_bytes || *frame_bytes > MAX_SAMPLE_READ_BYTES {
                    return None;
                }
                let frames = run
                    .samples_per_chunk
                    .min(PCM_WINDOW_FRAMES)
                    .min(MAX_SAMPLE_READ_BYTES / *frame_bytes);
                let start = sample
                    .saturating_sub(frames / 2)
                    .clamp(first, first + run.samples_per_chunk - frames);
                (start, frames)
            }
            Mp4AudioCodec::Flac(_) | Mp4AudioCodec::Mp3 => (sample, 1),
        };
        let offset = chunk_offsets[chunk].checked_add(sizes.offset(start) - sizes.offset(first))?;
        let read_len = usize::try_from(sizes.offset(start + count) - sizes.offset(start)).ok()?;
        if !(1..=MAX_SAMPLE_READ_BYTES).contains(&read_len)
            || offset.checked_add(read_len as u64)? > file_len
        {
            return None;
        }
        buf.resize(read_len, 0);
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
    duration_secs: f64,
    stsd: &'a [u8],
    stsc: &'a [u8],
    stsz: &'a [u8],
    stco: Option<&'a [u8]>,
    co64: Option<&'a [u8]>,
}

fn find_selected_audio_stbl<'a>(moov: &'a [u8], target_1based: usize) -> Option<AudioStbl<'a>> {
    // Fragmented MOV can have a valid, nonempty stbl for the initial mdat.
    // Later samples live in moof/trun and need the full libmpv demuxer.
    if find_child(moov, b"mvex").is_some() {
        return None;
    }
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
            duration_secs: full_track_duration(moov, trak, mdia)?,
            stsd: find_child(stbl, b"stsd")?,
            stsc: find_child(stbl, b"stsc")?,
            stsz: find_child(stbl, b"stsz")?,
            stco: find_child(stbl, b"stco"),
            co64: find_child(stbl, b"co64"),
        });
    }
    None
}

// Sampling by stbl index assumes all stored samples are presented, once, in order.
// Leave cuts, delays and splices to libmpv. A single whole-track edit is common.
fn full_track_duration(moov: &[u8], trak: &[u8], mdia: &[u8]) -> Option<f64> {
    fn field(data: &[u8], range: std::ops::Range<usize>) -> Option<u128> {
        let data = data.get(range)?;
        match data.len() {
            4 => Some(u128::from(u32::from_be_bytes(data.try_into().ok()?))),
            8 => Some(u128::from(u64::from_be_bytes(data.try_into().ok()?))),
            _ => None,
        }
    }

    fn timing(header: &[u8]) -> Option<(u128, u128)> {
        let (scale, duration) = match header.first()? {
            0 => (field(header, 12..16)?, field(header, 16..20)?),
            1 => (field(header, 20..24)?, field(header, 24..32)?),
            _ => return None,
        };
        (scale != 0).then_some((scale, duration))
    }

    let (media_scale, media_duration) = timing(find_child(mdia, b"mdhd")?)?;
    let Some(edts) = find_child(trak, b"edts") else {
        return Some(media_duration as f64 / media_scale as f64);
    };
    let elst = find_child(edts, b"elst")?;
    let edit = |range| field(elst, range);
    let (duration, start, rate) = match elst.first()? {
        0 => (edit(8..12)?, edit(12..16)?, edit(16..20)?),
        1 => (edit(8..16)?, edit(16..24)?, edit(24..28)?),
        _ => return None,
    };
    if edit(4..8)? != 1 || start != 0 || rate != (1 << 16) {
        return None;
    }
    let (movie_scale, _) = timing(find_child(moov, b"mvhd")?)?;
    // Converting between timescales may round up or down by less than one movie tick.
    ((duration * media_scale).abs_diff(media_duration * movie_scale) < media_scale)
        .then_some(duration as f64 / movie_scale as f64)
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

    let format = match fourcc {
        b"sowt" => match sample_size_bits {
            16 => PcmFormat::S16Le,
            24 => PcmFormat::S24Le,
            32 => PcmFormat::S32Le,
            _ => return None,
        },
        b"twos" => match sample_size_bits {
            8 => PcmFormat::S8,
            16 => PcmFormat::S16Be,
            24 => PcmFormat::S24Be,
            32 => PcmFormat::S32Be,
            _ => return None,
        },
        b"raw " => PcmFormat::U8,
        b"in24" => mov_pcm_format(entry, PcmFormat::S24Be, PcmFormat::S24Le)?,
        b"in32" => mov_pcm_format(entry, PcmFormat::S32Be, PcmFormat::S32Le)?,
        b"fl32" => mov_pcm_format(entry, PcmFormat::F32Be, PcmFormat::F32Le)?,
        b"fl64" => mov_pcm_format(entry, PcmFormat::F64Be, PcmFormat::F64Le)?,
        b"fLaC" => {
            // Child `dfLa` box carries 4-byte FullBox header + 4-byte FLAC metadata block header + 34-byte STREAMINFO.
            let sub = entry.get(28..)?;
            let dfla = find_child(sub, b"dfLa")?;
            let si = dfla.get(8..42)?;
            return Some(Mp4AudioCodec::Flac(parse_streaminfo(si)?));
        }
        b".mp3" => return Some(Mp4AudioCodec::Mp3),
        _ => return None,
    };
    Some(Mp4AudioCodec::Pcm {
        format,
        frame_bytes: channels * format.bytes_per_sample(),
    })
}

fn mov_pcm_format(entry: &[u8], big: PcmFormat, little: PcmFormat) -> Option<PcmFormat> {
    // QuickTime v1 adds four packet-size fields before the extension atoms.
    let extensions = match u16::from_be_bytes(entry.get(8..10)?.try_into().ok()?) {
        0 => entry.get(28..)?,
        1 => entry.get(44..)?,
        _ => return None,
    };
    let enda = find_child(extensions, b"wave")
        .and_then(|wave| find_child(wave, b"enda"))
        .or_else(|| find_child(extensions, b"enda"));
    match enda {
        None | Some([0, 0]) => Some(big),
        Some([0, 1]) => Some(little),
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

struct SampleSizes {
    count: usize,
    default_size: usize,
    // Cumulative bytes for variable-size packets. No table for fixed-size PCM.
    offsets: Vec<u64>,
}

impl SampleSizes {
    fn offset(&self, sample: usize) -> u64 {
        if self.default_size == 0 {
            self.offsets[sample]
        } else {
            sample as u64 * self.default_size as u64
        }
    }
}

fn parse_stsz(stsz: &[u8]) -> Option<SampleSizes> {
    let default_size = u32::from_be_bytes(stsz.get(4..8)?.try_into().ok()?) as usize;
    let count = u32::from_be_bytes(stsz.get(8..12)?.try_into().ok()?) as usize;
    let mut offsets = Vec::new();
    if default_size == 0 {
        let body = stsz.get(12..)?.get(..count.checked_mul(4)?)?;
        offsets.reserve(count + 1);
        offsets.push(0);
        for size in body.as_chunks::<4>().0 {
            offsets.push(offsets.last()? + u64::from(u32::from_be_bytes(*size)));
        }
    }
    Some(SampleSizes {
        count,
        default_size,
        offsets,
    })
}

struct StscEntry {
    first_chunk: usize,
    first_sample: usize,
    samples_per_chunk: usize,
}

fn parse_stsc(stsc: &[u8], chunks: usize, samples: usize) -> Option<Vec<StscEntry>> {
    let count = u32::from_be_bytes(stsc.get(4..8)?.try_into().ok()?) as usize;
    let body = stsc.get(8..)?.get(..count.checked_mul(12)?)?;
    let entries = body.as_chunks::<12>().0;
    let mut runs = Vec::with_capacity(count);
    let mut first_sample = 0usize;
    for (i, entry) in entries.iter().enumerate() {
        let first_chunk =
            (u32::from_be_bytes(entry[..4].try_into().ok()?) as usize).checked_sub(1)?;
        let samples_per_chunk = u32::from_be_bytes(entry[4..8].try_into().ok()?) as usize;
        let next = match entries.get(i + 1) {
            Some(next) => {
                (u32::from_be_bytes(next[..4].try_into().ok()?) as usize).checked_sub(1)?
            }
            None => chunks,
        };
        // Only the first sample description was decoded from stsd.
        if (i == 0 && first_chunk != 0)
            || next <= first_chunk
            || next > chunks
            || samples_per_chunk == 0
            || entry[8..] != 1u32.to_be_bytes()
        {
            return None;
        }
        runs.push(StscEntry {
            first_chunk,
            first_sample,
            samples_per_chunk,
        });
        first_sample =
            first_sample.checked_add((next - first_chunk).checked_mul(samples_per_chunk)?)?;
    }
    (samples > 0 && first_sample == samples).then_some(runs)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(body);
        bytes
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    fn pcm_track(chunks: &[(u32, u32)]) -> Vec<u8> {
        let mut entry = vec![0; 28];
        entry[17] = 1; // mono
        entry[19] = 16;
        entry[24..26].copy_from_slice(&8_000_u16.to_be_bytes());
        let stsd = atom(b"stsd", &[words(&[0, 1]), atom(b"sowt", &entry)].concat());
        let mut stsc = words(&[0, chunks.len() as u32]);
        let mut stco = stsc.clone();
        let mut samples = 0;
        for (index, &(offset, frames)) in chunks.iter().enumerate() {
            stsc.extend(words(&[index as u32 + 1, frames, 1]));
            stco.extend(offset.to_be_bytes());
            samples += frames;
        }
        let stsz = atom(b"stsz", &words(&[0, 2, samples]));
        let stbl = atom(
            b"stbl",
            &[stsd, atom(b"stsc", &stsc), atom(b"stco", &stco), stsz].concat(),
        );
        let hdlr = atom(b"hdlr", b"\0\0\0\0\0\0\0\0soun");
        let mdhd = atom(b"mdhd", &words(&[0, 0, 0, 8_000, samples, 0]));
        let mdia = atom(b"mdia", &[mdhd, hdlr, atom(b"minf", &stbl)].concat());
        atom(b"trak", &mdia)
    }

    #[test]
    fn fragmented_mov_falls_back_even_with_a_nonempty_initial_sample_table() {
        let track = pcm_track(&[(1024, 960_512)]);
        assert!(find_selected_audio_stbl(&track, 1).is_some());
        let trex = atom(b"trex", &words(&[0, 1, 1, 0, 0, 0]));
        let moov = [track, atom(b"mvex", &trex)].concat();
        assert!(find_selected_audio_stbl(&moov, 1).is_none());
    }

    #[test]
    fn mov_sample_probes_skip_edited_audio_but_keep_whole_track_edits() {
        // 16 s of mono PCM, loud for the first 8 s and silent for the last 8 s.
        let mut bytes = atom(b"ftyp", b"qt  ");
        let track = pcm_track(&[(bytes.len() as u32 + 8, 128_000)]);
        let mut pcm = 12_000_i16.to_le_bytes().repeat(64_000);
        pcm.resize(256_000, 0);
        bytes.extend(atom(b"mdat", &pcm));
        let scan = |edit: &[u32], seconds: u32| {
            let mvhd = atom(b"mvhd", &words(&[0, 0, 0, 1000, seconds * 1000]));
            let edts = atom(b"edts", &atom(b"elst", &words(edit)));
            let trak = atom(b"trak", &[edts.as_slice(), &track[8..]].concat());
            let moov = atom(b"moov", &[mvhd, trak].concat());
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&bytes).unwrap();
            file.write_all(&moov).unwrap();
            scan_mp4_file(
                &mut file,
                (bytes.len() + moov.len()) as u64,
                1,
                f64::from(seconds),
                &CancelToken::default(),
            )
        };
        let whole = scan(&[0, 1, 16_000, 0, 1 << 16], 16).unwrap();
        assert!(whole.iter().any(|&(sum, _)| sum > 0.));
        // The same intact track in a longer movie must not stretch its loud half to 16 s.
        assert!(scan(&[0, 1, 16_000, 0, 1 << 16], 32).is_none());
        // Only the silent half is presented. Direct probes would include discarded audio.
        assert!(scan(&[0, 1, 8_000, 64_000, 1 << 16], 8).is_none());
        assert!(scan(&[0, 1, 8_000, 0, 1 << 16], 8).is_none());
        let repeated = [0, 2, 16_000, 0, 1 << 16, 16_000, 0, 1 << 16];
        assert!(scan(&repeated, 32).is_none());
        assert!(scan(&[1 << 24, 1, 0, 16_000, 0, 0, 1 << 16], 16).is_some());
    }

    #[test]
    fn mov_pcm_reads_byte_order_from_the_version_one_wave_extension() {
        for (flag, expected) in [(0, PcmFormat::S24Be), (1, PcmFormat::S24Le)] {
            let mut entry = vec![0; 28];
            entry[9] = 1; // QuickTime version 1
            entry[17] = 1; // mono
            entry[19] = 16;
            entry.extend(words(&[1, 3, 3, 2]));
            let wave = [atom(b"frma", b"in24"), atom(b"enda", &[0, flag])].concat();
            entry.extend(atom(b"wave", &wave));
            let stsd = [words(&[0, 1]), atom(b"in24", &entry)].concat();
            assert!(matches!(
                parse_audio_stsd(&stsd),
                Some(Mp4AudioCodec::Pcm { format, frame_bytes: 3 }) if format == expected
            ));
        }
    }

    #[test]
    fn mov_pcm_probes_isolate_interleaved_tracks_and_follow_single_chunk_levels() {
        let mut bytes = atom(b"ftyp", b"qt  ");
        let first = bytes.len() as u32 + 8;
        let mut mdat = vec![0; 128 * 2];
        let second = first + mdat.len() as u32;
        for level in [3_000i16, 12_000] {
            mdat.extend(level.to_le_bytes().repeat(16_384));
        }
        let last = first + mdat.len() as u32;
        mdat.extend([0; 64 * 2]);
        bytes.extend(atom(b"mdat", &mdat));
        let silent = pcm_track(&[(first, 128), (last, 64)]);
        let stepped = pcm_track(&[(second, 32_768)]);
        bytes.extend(atom(b"moov", &[silent, stepped].concat()));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let cancel = CancelToken::default();
        let mut scan = |track, duration| {
            scan_mp4_file(&mut file, bytes.len() as u64, track, duration, &cancel)
        };
        assert!(scan(2, 8.).is_none());
        assert!(scan(2, 4.1).is_some()); // 4.096 s rounded within one bucket.
        let silent = scan(1, 192. / 8_000.).unwrap();
        assert!(silent.iter().all(|&(sum, _)| sum == 0.));
        let stepped = scan(2, 32_768. / 8_000.).unwrap();
        let levels: Vec<_> = stepped.iter().filter(|(_, count)| *count > 0).collect();
        assert!(levels.len() >= 2);
        assert!((levels.last().unwrap().0 / levels[0].0 - 16.).abs() < 1e-6);
    }

    #[test]
    fn mov_rejects_inconsistent_chunk_runs_and_indexes_variable_packets() {
        let sizes = parse_stsz(&words(&[0, 0, 3, 43, 51, 17])).unwrap();
        assert_eq!(sizes.offset(3) - sizes.offset(1), 68);
        assert!(parse_stsc(&words(&[0, 1, 1, 2, 1]), 2, sizes.count).is_none());
        assert!(parse_stsc(&words(&[0, 1, 1, 3, 2]), 1, sizes.count).is_none());
        assert!(parse_stsc(&words(&[0, 1, 2, 3, 1]), 2, sizes.count).is_none());
    }
}
