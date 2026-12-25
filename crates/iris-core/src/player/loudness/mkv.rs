//! Pure-Rust Matroska / WebM (`SeekHead -> Info + Tracks + Cues`) audio-only
//! sparse loudness scanner.
//!
//! Jumps directly to Cues cluster offsets and seeks *past* video SimpleBlock /
//! BlockGroup payloads without reading a single byte of video—reading only ~1–4 MiB
//! even on a 2–4 GiB cold-cache 4K video when the audio track is PCM, FLAC, or MP3.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use iris_base::rt::CancelToken;

use super::flac::{FlacStreamInfo, decode_flac_packet_rms, parse_streaminfo};
use super::mp3::decode_mp3_packet_rms;
use super::pcm::{PcmFormat, pcm_rms};
use super::{CURVE_POINTS, record_bucket, sparse_probe_count};

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
const ID_SEEK: u32 = 0x4DBB;
const ID_SEEK_ID: u32 = 0x53AB;
const ID_SEEK_POS: u32 = 0x53AC;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_AUDIO: u32 = 0xE1;
const ID_BIT_DEPTH: u32 = 0x6264;
const ID_CONTENT_ENCODINGS: u32 = 0x6D80;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_CLUSTER_POS: u32 = 0xF1;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CLUSTER_TS: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;

const MAX_TOP_ELEMENTS: usize = 64;
const MAX_SECTION_BYTES: usize = 8 * 1024 * 1024;
const MAX_CUE_POINTS: usize = 16_384;
const MAX_CLUSTER_CHILDREN: usize = 512;
const MAX_AUDIO_BLOCK_BYTES: usize = 64 * 1024;
const MAX_AUDIO_BLOCKS_PER_CLUSTER: usize = 4;

enum MkvAudioCodec {
    Pcm(PcmFormat),
    Flac(FlacStreamInfo),
    Mp3,
}

struct MkvAudioTrack {
    track_number: u64,
    codec: MkvAudioCodec,
}

/// Scans a Matroska/WebM file directly via `Cues` when the selected audio track
/// uses PCM, FLAC, or MP3. Returns `None` for other codecs or unindexed files
/// so `libmpv` handles them cleanly.
pub(super) fn scan_mkv_file(
    file: &mut File,
    file_len: u64,
    audio_track_1based: i64,
    duration: f64,
    cancel: &CancelToken,
) -> Option<Vec<(f64, u64)>> {
    if audio_track_1based <= 0 {
        return None;
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let (ebml_id, ebml_size, _) = read_ebml_header(file, file_len)?;
    if ebml_id != ID_EBML {
        return None;
    }
    let seg_start = file.stream_position().ok()?.checked_add(ebml_size)?;
    file.seek(SeekFrom::Start(seg_start)).ok()?;
    let (seg_id, seg_size, _) = read_ebml_header(file, file_len)?;
    if seg_id != ID_SEGMENT {
        return None;
    }
    let seg_data_start = file.stream_position().ok()?;
    let seg_end = seg_data_start.saturating_add(seg_size).min(file_len);

    // Scan leading metadata elements until the first Cluster to locate SeekHead, Info, Tracks, Cues.
    let mut info_pos = None;
    let mut tracks_pos = None;
    let mut cues_pos = None;
    let mut cursor = seg_data_start;
    for _ in 0..MAX_TOP_ELEMENTS {
        if cursor >= seg_end || cancel.is_cancelled() {
            break;
        }
        file.seek(SeekFrom::Start(cursor)).ok()?;
        let Some((id, size, hdr_len)) = read_ebml_header(file, seg_end) else {
            break;
        };
        let body = cursor + hdr_len;
        match id {
            ID_SEEK_HEAD => {
                if size <= MAX_SECTION_BYTES as u64 {
                    let buf = read_section(file, body, size as usize)?;
                    parse_seek_head(
                        &buf,
                        seg_data_start,
                        &mut info_pos,
                        &mut tracks_pos,
                        &mut cues_pos,
                    );
                }
            }
            ID_INFO => info_pos = Some(cursor),
            ID_TRACKS => tracks_pos = Some(cursor),
            ID_CUES => cues_pos = Some(cursor),
            ID_CLUSTER => break,
            _ => {}
        }
        cursor = body.checked_add(size)?;
    }

    let tracks_el_pos = tracks_pos?;
    let cues_el_pos = cues_pos?;

    // Parse Info -> TimestampScale (default 1_000_000 ns = 1 ms).
    let ts_scale_ns = if let Some(pos) = info_pos {
        read_element_body(file, pos, seg_end, ID_INFO)
            .and_then(|b| parse_timestamp_scale(&b))
            .unwrap_or(1_000_000)
    } else {
        1_000_000
    };
    let tick_secs = ts_scale_ns as f64 / 1e9;

    // Parse Tracks -> find the `audio_track_1based`-th audio track.
    let tracks_buf = read_element_body(file, tracks_el_pos, seg_end, ID_TRACKS)?;
    let selected = parse_selected_audio_track(&tracks_buf, audio_track_1based as usize)?;

    // Parse Cues -> (cue_time_secs, cluster_abs_offset).
    let cues_buf = read_element_body(file, cues_el_pos, seg_end, ID_CUES)?;
    let mut cues = parse_cues(&cues_buf, seg_data_start, tick_secs)?;
    cues.sort_unstable_by_key(|c| c.1);
    cues.dedup_by_key(|c| c.1);

    let probes = if duration < 60. {
        (duration as usize * 2).clamp(32, 96)
    } else {
        sparse_probe_count(duration)
    }
    .min(cues.len());

    let mut energy = vec![(0_f64, 0_u64); CURVE_POINTS];
    let mut hits = 0usize;
    let mut audio_buf = Vec::with_capacity(MAX_AUDIO_BLOCK_BYTES);

    for i in 0..probes {
        if cancel.is_cancelled() {
            return None;
        }
        let cue_idx = if probes == 1 {
            0
        } else {
            ((i as f64 + 0.5) / probes as f64 * cues.len() as f64)
                .floor()
                .min((cues.len() - 1) as f64) as usize
        };
        let (cue_secs, cluster_pos) = cues[cue_idx];
        if let Some((pos_secs, rms)) = probe_cluster_audio(
            file,
            cluster_pos,
            seg_end,
            tick_secs,
            cue_secs,
            &selected,
            &mut audio_buf,
            cancel,
        ) {
            record_bucket(&mut energy, pos_secs, duration, rms);
            hits += 1;
        }
    }

    (hits >= (probes / 2).max(1)).then_some(energy)
}

#[allow(clippy::too_many_arguments)]
fn probe_cluster_audio(
    file: &mut File,
    cluster_pos: u64,
    seg_end: u64,
    tick_secs: f64,
    fallback_secs: f64,
    track: &MkvAudioTrack,
    audio_buf: &mut Vec<u8>,
    cancel: &CancelToken,
) -> Option<(f64, f32)> {
    file.seek(SeekFrom::Start(cluster_pos)).ok()?;
    let (id, size, hdr_len) = read_ebml_header(file, seg_end)?;
    if id != ID_CLUSTER {
        return None;
    }
    let cluster_body = cluster_pos + hdr_len;
    let cluster_end = cluster_body.saturating_add(size).min(seg_end);

    let mut cursor = cluster_body;
    let mut cluster_ts: Option<u64> = None;
    let mut sum_sq = 0_f64;
    let mut block_hits = 0usize;
    let mut measured_secs = fallback_secs;

    for _ in 0..MAX_CLUSTER_CHILDREN {
        if cursor >= cluster_end
            || block_hits >= MAX_AUDIO_BLOCKS_PER_CLUSTER
            || cancel.is_cancelled()
        {
            break;
        }
        file.seek(SeekFrom::Start(cursor)).ok()?;
        let Some((cid, csize, chdr)) = read_ebml_header(file, cluster_end) else {
            break;
        };
        let cbody = cursor + chdr;
        let next = cbody.saturating_add(csize).min(cluster_end);

        match cid {
            ID_CLUSTER_TS if csize <= 8 => {
                let mut raw = [0u8; 8];
                let n = csize as usize;
                file.read_exact(&mut raw[..n]).ok()?;
                cluster_ts = Some(read_be_uint(&raw[..n]));
            }
            ID_SIMPLE_BLOCK => {
                if let Some((rel_ts, rms)) =
                    read_matching_block(file, cbody, csize, track, audio_buf)
                {
                    if let Some(cts) = cluster_ts {
                        measured_secs = (cts as f64 + f64::from(rel_ts)).max(0.) * tick_secs;
                    }
                    sum_sq += f64::from(rms) * f64::from(rms);
                    block_hits += 1;
                }
            }
            ID_BLOCK_GROUP => {
                let mut gcur = cbody;
                for _ in 0..16 {
                    if gcur >= next {
                        break;
                    }
                    file.seek(SeekFrom::Start(gcur)).ok()?;
                    let Some((gid, gsize, ghdr)) = read_ebml_header(file, next) else {
                        break;
                    };
                    let gbody = gcur + ghdr;
                    if gid == ID_BLOCK {
                        if let Some((rel_ts, rms)) =
                            read_matching_block(file, gbody, gsize, track, audio_buf)
                        {
                            if let Some(cts) = cluster_ts {
                                measured_secs =
                                    (cts as f64 + f64::from(rel_ts)).max(0.) * tick_secs;
                            }
                            sum_sq += f64::from(rms) * f64::from(rms);
                            block_hits += 1;
                        }
                        break;
                    }
                    gcur = gbody.saturating_add(gsize);
                }
            }
            _ => {}
        }
        cursor = next;
    }

    (block_hits > 0).then(|| (measured_secs, (sum_sq / block_hits as f64).sqrt() as f32))
}

/// Checks only the tiny leading track-number VINT of a SimpleBlock / Block.
/// Video tracks return `None` immediately without reading the video payload!
fn read_matching_block(
    file: &mut File,
    body_pos: u64,
    size: u64,
    track: &MkvAudioTrack,
    audio_buf: &mut Vec<u8>,
) -> Option<(i16, f32)> {
    if size < 5 {
        return None;
    }
    file.seek(SeekFrom::Start(body_pos)).ok()?;
    let mut prefix = [0u8; 11];
    let prefix_n = (size as usize).min(prefix.len());
    file.read_exact(&mut prefix[..prefix_n]).ok()?;
    let (track_num, vint_len) = parse_vint_value(&prefix[..prefix_n])?;
    if track_num != track.track_number {
        // Non-matching track (almost always video): do NOT read its payload!
        return None;
    }
    let hdr_len = vint_len + 3; // track VINT + 2-byte i16 rel_ts + 1-byte flags
    if size <= hdr_len as u64 {
        return None;
    }
    let rel_ts = i16::from_be_bytes([prefix[vint_len], prefix[vint_len + 1]]);
    let flags = prefix[vint_len + 2];
    let lacing = (flags >> 1) & 0x03;

    let payload_len = (size - hdr_len as u64).min(MAX_AUDIO_BLOCK_BYTES as u64) as usize;
    audio_buf.clear();
    audio_buf.resize(payload_len, 0);
    file.seek(SeekFrom::Start(body_pos + hdr_len as u64)).ok()?;
    file.read_exact(audio_buf).ok()?;

    let payload = strip_lacing_header(audio_buf, lacing)?;
    let rms = match &track.codec {
        MkvAudioCodec::Pcm(fmt) => pcm_rms(payload, *fmt)?,
        MkvAudioCodec::Flac(info) => decode_flac_packet_rms(payload, info)?,
        MkvAudioCodec::Mp3 => decode_mp3_packet_rms(payload)?,
    };
    Some((rel_ts, rms))
}

/// Strips optional Matroska lacing header and returns the first frame (for
/// framed codecs) or the concatenated payload (for raw PCM/MP3).
fn strip_lacing_header(data: &[u8], lacing: u8) -> Option<&[u8]> {
    match lacing {
        0 => Some(data),
        2 => {
            // Fixed-size lacing: 1 byte (num_frames - 1) followed by equal-sized frames.
            let num_frames = usize::from(*data.first()?) + 1;
            let body = &data[1..];
            let frame_len = body.len() / num_frames;
            (frame_len > 0).then_some(&body[..frame_len])
        }
        1 => {
            // Xiph lacing: 1 byte (num_frames - 1), then (num_frames - 1) Xiph sizes.
            let num_frames = usize::from(*data.first()?) + 1;
            let mut pos = 1usize;
            let mut first_len = 0usize;
            for f in 0..num_frames - 1 {
                let mut sz = 0usize;
                loop {
                    let b = *data.get(pos)?;
                    pos += 1;
                    sz = sz.checked_add(usize::from(b))?;
                    if b != 255 {
                        break;
                    }
                }
                if f == 0 {
                    first_len = sz;
                }
            }
            let end = pos.checked_add(first_len)?.min(data.len());
            (end > pos).then_some(&data[pos..end])
        }
        3 => {
            // EBML lacing: 1 byte (num_frames - 1), first unsigned VINT size, then signed deltas.
            let num_frames = usize::from(*data.first()?) + 1;
            let mut pos = 1usize;
            let (first_len_u64, n) = parse_vint_value(&data[pos..])?;
            pos += n;
            for _ in 1..num_frames - 1 {
                let (_, dn) = parse_vint_value(&data[pos..])?;
                pos += dn;
            }
            let end = pos.checked_add(first_len_u64 as usize)?.min(data.len());
            (end > pos).then_some(&data[pos..end])
        }
        _ => None,
    }
}

fn read_element_body(file: &mut File, pos: u64, limit: u64, expected_id: u32) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(pos)).ok()?;
    let (id, size, hdr_len) = read_ebml_header(file, limit)?;
    if id != expected_id || size > MAX_SECTION_BYTES as u64 {
        return None;
    }
    read_section(file, pos + hdr_len, size as usize)
}

fn read_section(file: &mut File, pos: u64, len: usize) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(pos)).ok()?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn parse_seek_head(
    buf: &[u8],
    seg_data_start: u64,
    info_pos: &mut Option<u64>,
    tracks_pos: &mut Option<u64>,
    cues_pos: &mut Option<u64>,
) {
    for (id, body) in EbmlIter::new(buf) {
        if id != ID_SEEK {
            continue;
        }
        let mut target_id = None;
        let mut rel_pos = None;
        for (sid, sbody) in EbmlIter::new(body) {
            if sid == ID_SEEK_ID && !sbody.is_empty() && sbody.len() <= 4 {
                target_id = Some(read_be_uint(sbody) as u32);
            } else if sid == ID_SEEK_POS && sbody.len() <= 8 {
                rel_pos = Some(read_be_uint(sbody));
            }
        }
        if let (Some(tid), Some(rp)) = (target_id, rel_pos)
            && let Some(abs) = seg_data_start.checked_add(rp)
        {
            match tid {
                ID_INFO => *info_pos = Some(abs),
                ID_TRACKS => *tracks_pos = Some(abs),
                ID_CUES => *cues_pos = Some(abs),
                _ => {}
            }
        }
    }
}

fn parse_timestamp_scale(buf: &[u8]) -> Option<u64> {
    for (id, body) in EbmlIter::new(buf) {
        if id == ID_TIMESTAMP_SCALE && !body.is_empty() && body.len() <= 8 {
            let v = read_be_uint(body);
            return (v > 0).then_some(v);
        }
    }
    None
}

fn parse_selected_audio_track(buf: &[u8], audio_track_1based: usize) -> Option<MkvAudioTrack> {
    let mut audio_seen = 0usize;
    for (id, body) in EbmlIter::new(buf) {
        if id != ID_TRACK_ENTRY {
            continue;
        }
        let mut track_num = None;
        let mut track_type = None;
        let mut codec_id: Option<&str> = None;
        let mut codec_private: Option<&[u8]> = None;
        let mut bit_depth = 16u64;
        let mut has_encoding = false;

        for (tid, tbody) in EbmlIter::new(body) {
            match tid {
                ID_TRACK_NUMBER if tbody.len() <= 8 => track_num = Some(read_be_uint(tbody)),
                ID_TRACK_TYPE if tbody.len() <= 8 => track_type = Some(read_be_uint(tbody)),
                ID_CODEC_ID => codec_id = std::str::from_utf8(tbody).ok(),
                ID_CODEC_PRIVATE => codec_private = Some(tbody),
                ID_CONTENT_ENCODINGS => has_encoding = true,
                ID_AUDIO => {
                    for (aid, abody) in EbmlIter::new(tbody) {
                        if aid == ID_BIT_DEPTH && abody.len() <= 8 {
                            bit_depth = read_be_uint(abody);
                        }
                    }
                }
                _ => {}
            }
        }

        if track_type != Some(2) {
            continue;
        }
        audio_seen += 1;
        if audio_seen != audio_track_1based {
            continue;
        }
        if has_encoding {
            return None;
        }
        let track_number = track_num?;
        let codec = match codec_id? {
            "A_PCM/INT/LIT" => MkvAudioCodec::Pcm(match bit_depth {
                8 => PcmFormat::U8,
                16 => PcmFormat::S16Le,
                24 => PcmFormat::S24Le,
                32 => PcmFormat::S32Le,
                _ => return None,
            }),
            "A_PCM/INT/BIG" => MkvAudioCodec::Pcm(match bit_depth {
                8 => PcmFormat::S8,
                16 => PcmFormat::S16Be,
                24 => PcmFormat::S24Be,
                32 => PcmFormat::S32Be,
                _ => return None,
            }),
            "A_PCM/FLOAT/IEEE" => MkvAudioCodec::Pcm(match bit_depth {
                32 => PcmFormat::F32Le,
                64 => PcmFormat::F64Le,
                _ => return None,
            }),
            "A_FLAC" => {
                let priv_bytes = codec_private?;
                if priv_bytes.len() < 42 || &priv_bytes[0..4] != b"fLaC" {
                    return None;
                }
                MkvAudioCodec::Flac(parse_streaminfo(&priv_bytes[8..42])?)
            }
            "A_MPEG/L3" => MkvAudioCodec::Mp3,
            _ => return None,
        };
        return Some(MkvAudioTrack {
            track_number,
            codec,
        });
    }
    None
}

fn parse_cues(buf: &[u8], seg_data_start: u64, tick_secs: f64) -> Option<Vec<(f64, u64)>> {
    let mut cues = Vec::new();
    for (id, body) in EbmlIter::new(buf) {
        if id != ID_CUE_POINT {
            continue;
        }
        let mut cue_time = None;
        let mut cluster_rel = None;
        for (cid, cbody) in EbmlIter::new(body) {
            if cid == ID_CUE_TIME && cbody.len() <= 8 {
                cue_time = Some(read_be_uint(cbody));
            } else if cid == ID_CUE_TRACK_POSITIONS && cluster_rel.is_none() {
                for (pid, pbody) in EbmlIter::new(cbody) {
                    if pid == ID_CUE_CLUSTER_POS && pbody.len() <= 8 {
                        cluster_rel = Some(read_be_uint(pbody));
                    }
                }
            }
        }
        if let (Some(ct), Some(cr)) = (cue_time, cluster_rel)
            && let Some(abs) = seg_data_start.checked_add(cr)
        {
            // A prefix would probe only the start of the file and extend its
            // last level to the end. Let libmpv seek across the whole track.
            if cues.len() == MAX_CUE_POINTS {
                return None;
            }
            cues.push((ct as f64 * tick_secs, abs));
        }
    }
    (!cues.is_empty()).then_some(cues)
}

struct EbmlIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> EbmlIter<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
}

impl<'a> Iterator for EbmlIter<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.data.len() {
            return None;
        }
        let (id, id_len) = parse_ebml_id(&self.data[self.pos..])?;
        self.pos += id_len;
        let (size, sz_len) = parse_vint_value(&self.data[self.pos..])?;
        self.pos += sz_len;
        let end = self.pos.checked_add(size as usize)?;
        if end > self.data.len() {
            self.pos = self.data.len();
            return None;
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Some((id, slice))
    }
}

fn read_ebml_header(file: &mut File, limit: u64) -> Option<(u32, u64, u64)> {
    let pos = file.stream_position().ok()?;
    let avail = limit.checked_sub(pos)? as usize;
    if avail < 2 {
        return None;
    }
    let mut buf = [0u8; 12];
    let n = avail.min(buf.len());
    file.read_exact(&mut buf[..n]).ok()?;
    let (id, id_len) = parse_ebml_id(&buf[..n])?;
    let (size, sz_len) = parse_vint_value(&buf[id_len..n])?;
    let hdr_len = (id_len + sz_len) as u64;
    file.seek(SeekFrom::Start(pos + hdr_len)).ok()?;
    Some((id, size, hdr_len))
}

fn parse_ebml_id(b: &[u8]) -> Option<(u32, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || len > b.len() {
        return None;
    }
    let mut id = 0u32;
    for &byte in &b[..len] {
        id = (id << 8) | u32::from(byte);
    }
    Some((id, len))
}

fn parse_vint_value(b: &[u8]) -> Option<(u64, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || len > b.len() {
        return None;
    }
    let mask = if len == 8 { 0 } else { (1u8 << (8 - len)) - 1 };
    let mut val = u64::from(first & mask);
    let mut all_ones = (first & mask) == mask;
    for &byte in &b[1..len] {
        val = (val << 8) | u64::from(byte);
        all_ones &= byte == 0xFF;
    }
    if all_ones {
        // Unknown/indefinite EBML size (e.g. live/unbounded Segment).
        return Some((u64::MAX / 2, len));
    }
    Some((val, len))
}

fn read_be_uint(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &byte in b {
        v = (v << 8) | u64::from(byte);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_cue_index_falls_back_instead_of_sampling_only_the_prefix() {
        let mut buf = Vec::new();
        for index in 0..=MAX_CUE_POINTS {
            if index == MAX_CUE_POINTS {
                assert_eq!(parse_cues(&buf, 0, 0.001).unwrap().len(), MAX_CUE_POINTS);
            }
            // CuePoint with a timestamp, track 1 and a distinct cluster offset.
            buf.extend([0xBB, 0x8F, 0xB3, 0x82]);
            buf.extend((index as u16).to_be_bytes());
            buf.extend([0xB7, 0x89, 0xF7, 0x81, 1, 0xF1, 0x84]);
            buf.extend(((index as u32 + 1) * 1024).to_be_bytes());
        }
        assert!(parse_cues(&buf, 0, 0.001).is_none());
    }
}
