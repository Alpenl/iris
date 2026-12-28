//! Loudness curve of a local file or an admitted playback relay, used by the highlights timeline.
//!
//! Two-tier strictly per-instance isolated architecture:
//! 1. **Pure-Rust direct audio probe fast path** (zero `libmpv` startup, zero
//!    temporary files, zero resampling, zero video bytes read):
//!    - `WAV / RF64` & `AIFF / AIFC` (PCM): ~0.1–0.3 ms.
//!    - Native `FLAC` (RFC 9639 frame decoder + `SEEKTABLE` / CRC-8 sync): ~1.5–4 ms.
//!    - Standalone `MP3` (`nanomp3-core`, ID3 + Xing TOC / byte-offset probes): ~2–6 ms.
//!    - `MKV / WebM` (`SeekHead -> Tracks + Cues`) & `MP4 / M4A / MOV` (`moov -> stbl`)
//!      when the selected audio track is PCM, FLAC, or MP3 (skips 100% of video
//!      packets via `SeekFrom::Current`): ~2–8 ms even on 2 GiB cold-cache videos.
//! 2. **Per-instance isolated `libmpv` fallback** (for AAC, Opus, Vorbis, AC-3,
//!    DTS, ALAC, unindexed containers, etc.):
//!    - Short/small files: single low-rate (4–8 kHz) mono PCM pass.
//!    - Long audio & large videos: single persistent headless `libmpv` running
//!      monotonic forward keyframe-seek probes (`af-metadata/loud`, zero disk writes).

mod flac;
mod mkv;
mod mp3;
mod mp4;
mod pcm;

use anyhow::{Context, Result, bail, ensure};
use iris_base::rt::CancelToken;
use iris_mpv::{EndReason, Event, Format, Mpv};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

/// Evenly spaced samples of a timeline curve.
pub const CURVE_POINTS: usize = 256;
const LINEAR_SHORT_SAMPLE_RATE: u32 = 8_000;
const LINEAR_MEDIUM_SAMPLE_RATE: u32 = 4_000;
const SPARSE_SAMPLE_RATE: u32 = 4_000;
const RESAMPLE_FILTER_SIZE: u32 = 4;
const SPARSE_WINDOW_SAMPLES: u32 = 1_024;
const LINEAR_SCAN_MAX_BYTES: u64 = 32 * 1024 * 1024;
const LOCAL_LINEAR_SCAN_MAX_SECS: f64 = 15. * 60.;
const LINEAR_FALLBACK_MAX_BYTES: u64 = 256 * 1024 * 1024;
const SPARSE_MIN_DURATION_SECS: f64 = 60.;
const SPARSE_MIN_PROBES: usize = 32;
const SPARSE_MAX_PROBES: usize = 96;
const SPARSE_MIN_SPACING_SECS: f64 = 2.;
const SPARSE_PROBES_PER_STEP: usize = 12;
const MIN_DURATION_SECS: f64 = 5.;
const MAX_DURATION_SECS: f64 = 4. * 3600.;
/// Upper bound on local file size eligible for background loudness scanning.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Peak RMS below about -60 dBFS is treated as silence instead of amplified noise.
const SILENCE_RMS: f32 = 0.001;
const AF_META_PROP_ID: u64 = 1;
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_META_WAIT: Duration = Duration::from_millis(150);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SCAN_TIME: Duration = Duration::from_secs(90);
const EVENT_POLL_SECS: f64 = 0.025;
const META_POLL_SECS: f64 = 0.005;

/// File revision and track that a finished curve belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoudnessKey {
    path: PathBuf,
    track: i64,
    bytes: u64,
    modified: Option<SystemTime>,
}

impl LoudnessKey {
    /// `None` when the source must not be scanned: network volumes, missing files
    /// and files above the size limit.
    pub fn read(path: &Path, track: i64) -> Option<Self> {
        if track <= 0 || !path.is_absolute() || crate::library::is_slow_network_path(path) {
            return None;
        }
        let meta = std::fs::metadata(path).ok()?;
        (meta.is_file() && meta.len() <= MAX_FILE_BYTES).then(|| Self {
            path: path.to_path_buf(),
            track,
            bytes: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanMode {
    Linear,
    Sparse {
        total_probes: usize,
        next_probe: usize,
        probe_hits: usize,
    },
}

enum ScanInput {
    File(LoudnessKey),
    Relay { url: String, track: i64, bytes: u64 },
}

impl ScanInput {
    fn can_retry_linearly(&self) -> bool {
        matches!(self, Self::File(key) if key.bytes <= LINEAR_FALLBACK_MAX_BYTES)
    }

    fn load(&self, player: &Mpv) -> Result<(i64, String)> {
        let (source, track, options) = match self {
            Self::File(key) => {
                ensure!(
                    key.path.is_absolute() && key.path.is_file(),
                    "invalid loudness file"
                );
                (
                    key.path.to_str().context("invalid path")?,
                    key.track,
                    Vec::new(),
                )
            }
            Self::Relay { url, track, .. } => (url.as_str(), *track, super::scoped::options(None)),
        };
        let aid = track.to_string();
        let mut opts: Vec<_> = options.iter().map(|(k, v)| (*k, v.as_str())).collect();
        opts.push(("aid", aid.as_str()));
        Ok((player.loadfile_with_options(source, "replace", &opts)?, aid))
    }
}

struct SparseSession {
    player: Mpv,
    entry: i64,
    started: Instant,
}

/// Incremental scan. Call [`Self::step`] off the UI thread until it returns `true`.
pub struct LoudnessScan {
    input: ScanInput,
    duration: f64,
    mode: ScanMode,
    tried_fast_path: bool,
    sparse_session: Option<SparseSession>,
    energy: Vec<(f64, u64)>,
    done: bool,
}

impl LoudnessScan {
    pub fn new(key: LoudnessKey, duration: f64) -> Option<Self> {
        if !(MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&duration) {
            return None;
        }
        let mode = choose_scan_mode(key.bytes, duration);
        Some(Self::start(ScanInput::File(key), duration, mode))
    }

    fn start(input: ScanInput, duration: f64, mode: ScanMode) -> Self {
        Self {
            input,
            duration,
            mode,
            tried_fast_path: false,
            sparse_session: None,
            energy: vec![(0., 0); CURVE_POINTS],
            done: false,
        }
    }

    /// Large relays require bounded range reads even when the media is short.
    /// For long, highly compressed audio, bound the temporary PCM output too.
    pub fn relay_needs_probes(bytes: u64, duration: f64) -> bool {
        let pcm_bytes = duration * f64::from(linear_sample_rate(duration)) * 2.;
        bytes > LINEAR_SCAN_MAX_BYTES || pcm_bytes > LINEAR_SCAN_MAX_BYTES as f64
    }

    /// Only host-issued opaque loopback resources are decoded. Both scan modes
    /// apply the same demuxer policy as foreground playback. A failed remote
    /// seek must never cause an unbounded linear retry.
    pub fn relay_curve(
        url: &str,
        track: i64,
        duration: f64,
        bytes: u64,
        cancel: &CancelToken,
    ) -> Option<Vec<f32>> {
        let parsed = url::Url::parse(url).ok()?;
        if parsed.scheme() != "http"
            || parsed.host_str() != Some("127.0.0.1")
            || !parsed.path().starts_with("/v2/")
            || !duration.is_finite()
            || duration < MIN_DURATION_SECS
            || track <= 0
            || bytes == 0
            || cancel.is_cancelled()
        {
            return None;
        }
        let mode = if Self::relay_needs_probes(bytes, duration) {
            ScanMode::Sparse {
                total_probes: sparse_probe_count(duration).min(64),
                next_probe: 0,
                probe_hits: 0,
            }
        } else {
            ScanMode::Linear
        };
        let mut scan = Self::start(
            ScanInput::Relay {
                url: url.to_owned(),
                track,
                bytes,
            },
            duration,
            mode,
        );
        loop {
            if scan.step(cancel).ok()? {
                return scan.curve();
            }
        }
    }

    /// Runs the next bounded slice of the scan and reports whether the whole
    /// track is covered.
    pub fn step(&mut self, cancel: &CancelToken) -> Result<bool> {
        ensure!(!self.done, "loudness scan already finished");
        ensure!(!cancel.is_cancelled(), "loudness scan cancelled");

        if !self.tried_fast_path
            && let ScanInput::File(key) = &self.input
        {
            self.tried_fast_path = true;
            if let Some(energy) =
                try_fast_scan(&key.path, key.bytes, key.track, self.duration, cancel)
            {
                ensure!(!cancel.is_cancelled(), "loudness scan cancelled");
                self.energy = energy;
                self.done = true;
                return Ok(true);
            }
            ensure!(!cancel.is_cancelled(), "loudness scan cancelled");
        }

        match self.mode {
            ScanMode::Linear => self.run_linear(cancel),
            ScanMode::Sparse { .. } => self.step_sparse(cancel),
        }
    }

    /// The curve so far, scaled to its own peak. Unscanned parts stay at zero;
    /// `None` when everything heard so far is silent.
    pub fn curve(&self) -> Option<Vec<f32>> {
        normalized_curve(&self.energy, self.done)
    }

    fn run_linear(&mut self, cancel: &CancelToken) -> Result<bool> {
        let sample_rate = linear_sample_rate(self.duration);
        self.energy = decode_linear_energy(&self.input, self.duration, sample_rate, cancel)
            .context("linear loudness decode")?;
        self.done = true;
        Ok(true)
    }

    fn ensure_sparse_session(&mut self, cancel: &CancelToken) -> Result<bool> {
        if self.sparse_session.is_some() {
            return Ok(true);
        }
        let (session, seekable) =
            open_sparse_session(&self.input, cancel).context("open sparse loudness decoder")?;
        if !seekable {
            drop(session);
            if self.input.can_retry_linearly() {
                self.mode = ScanMode::Linear;
                return Ok(false);
            }
            bail!("unseekable large media skipped");
        }
        self.sparse_session = Some(session);
        Ok(true)
    }

    fn step_sparse(&mut self, cancel: &CancelToken) -> Result<bool> {
        if !self.ensure_sparse_session(cancel)? {
            return self.run_linear(cancel);
        }
        let (total_probes, mut next_probe, mut probe_hits) = match self.mode {
            ScanMode::Sparse {
                total_probes,
                next_probe,
                probe_hits,
            } => (total_probes, next_probe, probe_hits),
            ScanMode::Linear => return self.run_linear(cancel),
        };
        let batch_end = (next_probe + SPARSE_PROBES_PER_STEP).min(total_probes);
        let step_secs = self.duration / total_probes as f64;
        let max_target = (self.duration - 0.5).max(0.);

        while next_probe < batch_end {
            if cancel.is_cancelled() {
                self.sparse_session = None;
                bail!("loudness scan cancelled");
            }
            let Some(session) = self.sparse_session.as_mut() else {
                bail!("loudness decoder unavailable");
            };
            if session.started.elapsed() > MAX_SCAN_TIME {
                self.sparse_session = None;
                bail!("loudness scan timed out");
            }

            let target = ((next_probe as f64 + 0.5) * step_secs).min(max_target);
            let target_str = format!("{target:.3}");
            if let Err(err) = session
                .player
                .command(&["seek", &target_str, "absolute+keyframes"])
            {
                return self.finish_or_fallback_sparse(probe_hits, Err(err.into()), cancel);
            }

            match wait_sparse_probe(session, target, cancel)? {
                ProbeOutcome::Sample { pos, rms } => {
                    record_bucket(&mut self.energy, pos, self.duration, rms);
                    probe_hits += 1;
                }
                ProbeOutcome::Skipped => {}
                ProbeOutcome::EndFile { reason, error } => {
                    return self.finish_or_fallback_sparse(
                        probe_hits,
                        check_audio_eof(reason, error),
                        cancel,
                    );
                }
            }

            next_probe += 1;
            if next_probe == 3 && probe_hits == 0 {
                return self.finish_or_fallback_sparse(0, Ok(()), cancel);
            }
        }

        self.mode = ScanMode::Sparse {
            total_probes,
            next_probe,
            probe_hits,
        };
        if next_probe >= total_probes {
            return self.finish_or_fallback_sparse(probe_hits, Ok(()), cancel);
        }
        Ok(false)
    }

    fn finish_or_fallback_sparse(
        &mut self,
        probe_hits: usize,
        result: Result<()>,
        cancel: &CancelToken,
    ) -> Result<bool> {
        self.sparse_session = None;
        if probe_hits == 0 && self.input.can_retry_linearly() {
            self.mode = ScanMode::Linear;
            self.energy.fill((0., 0));
            return self.run_linear(cancel);
        }
        // Only successful scans may extend the last sample to the end and enter the UI cache.
        result?;
        ensure!(probe_hits > 0, "loudness seek probes failed");
        if matches!(self.input, ScanInput::Relay { .. }) {
            // An upstream server may ignore ranges or terminate a seek early.
            // Never stretch one opening sample across the rest of a movie.
            ensure!(
                self.energy
                    .chunks(CURVE_POINTS / 8)
                    .all(|part| part.iter().any(|&(_, n)| n > 0)),
                "incomplete relay scan"
            );
        }
        self.done = true;
        Ok(true)
    }
}

/// Sniffs container magic bytes and dispatches to the zero-`libmpv` pure-Rust
/// direct scanner when supported. Returns `None` to fall back to `libmpv`.
fn try_fast_scan(
    path: &Path,
    file_len: u64,
    track: i64,
    duration: f64,
    cancel: &CancelToken,
) -> Option<Vec<(f64, u64)>> {
    if file_len < 16 || cancel.is_cancelled() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut magic = [0u8; 12];
    file.read_exact(&mut magic).ok()?;

    if matches!(
        (&magic[0..4], &magic[8..12]),
        (b"RIFF" | b"RF64", b"WAVE") | (b"FORM", b"AIFF" | b"AIFC")
    ) {
        return (track == 1)
            .then(|| pcm::scan_wav_or_aiff(&mut file, file_len, duration, cancel))
            .flatten();
    }
    if &magic[0..4] == b"fLaC" {
        return (track == 1)
            .then(|| flac::scan_flac_file(&mut file, file_len, duration, cancel))
            .flatten();
    }
    if &magic[0..4] == b"\x1A\x45\xDF\xA3" {
        return mkv::scan_mkv_file(&mut file, file_len, track, duration, cancel);
    }
    if &magic[4..8] == b"ftyp" {
        return mp4::scan_mp4_file(&mut file, file_len, track, duration, cancel);
    }
    if track == 1 && (&magic[0..3] == b"ID3" || (magic[0] == 0xFF && (magic[1] & 0xE0) == 0xE0)) {
        return mp3::scan_mp3_file(&mut file, file_len, duration, cancel);
    }
    None
}

enum ProbeOutcome {
    Sample { pos: f64, rms: f32 },
    Skipped,
    EndFile { reason: EndReason, error: i32 },
}

fn check_audio_eof(reason: EndReason, error: i32) -> Result<()> {
    ensure!(
        reason == EndReason::Eof && error >= 0,
        "audio decode failed"
    );
    Ok(())
}

pub(super) fn sparse_probe_count(duration: f64) -> usize {
    ((duration / SPARSE_MIN_SPACING_SECS).floor() as usize)
        .clamp(SPARSE_MIN_PROBES, SPARSE_MAX_PROBES)
}

fn choose_scan_mode(bytes: u64, duration: f64) -> ScanMode {
    if duration >= SPARSE_MIN_DURATION_SECS
        && (bytes > LINEAR_SCAN_MAX_BYTES || duration > LOCAL_LINEAR_SCAN_MAX_SECS)
    {
        ScanMode::Sparse {
            total_probes: sparse_probe_count(duration),
            next_probe: 0,
            probe_hits: 0,
        }
    } else {
        ScanMode::Linear
    }
}

fn linear_sample_rate(duration: f64) -> u32 {
    if duration < SPARSE_MIN_DURATION_SECS {
        LINEAR_SHORT_SAMPLE_RATE
    } else {
        LINEAR_MEDIUM_SAMPLE_RATE
    }
}

fn sparse_lavfi_graph() -> String {
    // Only compiled integer constants enter the filter graph; never user or media strings.
    format!(
        "@loud:lavfi=[aformat=channel_layouts=mono,aresample={SPARSE_SAMPLE_RATE}:filter_size={RESAMPLE_FILTER_SIZE}:linear_interp=1,asetnsamples=n={SPARSE_WINDOW_SAMPLES}:p=0,astats=metadata=1:reset=1:measure_overall=RMS_level:measure_perchannel=none]"
    )
}

fn configure_headless_decoder(player: &mut Mpv) -> Result<()> {
    for (key, value) in [
        ("config", "no"),
        ("terminal", "no"),
        ("input-default-bindings", "no"),
        ("access-references", "no"),
        ("autoload-files", "no"),
        ("audio-file-auto", "no"),
        ("audio-display", "no"),
        ("sub-auto", "no"),
        ("sid", "no"),
        ("vid", "no"),
        ("vo", "null"),
        ("ad-lavc-threads", "1"),
        ("cache", "no"),
        ("demuxer-max-back-bytes", "0"),
        ("demuxer-lavf-o", "protocol_whitelist=file"),
        ("idle", "yes"),
    ] {
        player.set_option(key, value)?;
    }
    super::backend::disable_optional_mpv_scripts(player)
}

fn normalized_curve(energy: &[(f64, u64)], done: bool) -> Option<Vec<f32>> {
    // Unscanned buckets are unknown, not silence. Exclude them from the
    // smoothing window, then pad the display to the full timeline width.
    let end = if done {
        energy.len()
    } else {
        energy.iter().rposition(|&(_, count)| count != 0)? + 1
    };
    let rms = interpolate_energy(&energy[..end], done);
    let mut curve = smooth_curve(&rms);
    curve.resize(CURVE_POINTS, 0.);
    let peak = curve.iter().copied().fold(0., f32::max);
    if peak < SILENCE_RMS {
        return None;
    }
    for value in &mut curve {
        *value /= peak;
    }
    Some(curve)
}

fn decode_linear_energy(
    input: &ScanInput,
    duration: f64,
    sample_rate: u32,
    cancel: &CancelToken,
) -> Result<Vec<(f64, u64)>> {
    ensure!(!cancel.is_cancelled(), "loudness scan cancelled");
    let output = tempfile::NamedTempFile::new()?;
    let swr_opts = format!("filter_size={RESAMPLE_FILTER_SIZE},linear_interp=1");

    let mut player = Mpv::create()?;
    configure_headless_decoder(&mut player)?;
    for (key, value) in [
        ("audio-swresample-o", swr_opts.as_str()),
        ("demuxer-max-bytes", "512KiB"),
        ("demuxer-readahead-secs", "1"),
    ] {
        player.set_option(key, value)?;
    }
    if let ScanInput::Relay { bytes, .. } = input {
        // Fragmented MP4 may seek to the end for its index and then rewind.
        // Keep the bounded compressed stream available across those seeks.
        let buffer = (*bytes).clamp(128 << 10, LINEAR_SCAN_MAX_BYTES);
        player.set_option("stream-buffer-size", &buffer.to_string())?;
    }
    super::backend::initialize_pcm_output(&mut player, output.path(), sample_rate)?;

    let (entry, track_str) = input.load(&player)?;
    let started = Instant::now();
    let mut selected = false;
    let expected_samples = (duration * f64::from(sample_rate)).round() as usize;
    let exact_bytes = expected_samples * 2;
    let max_bytes = ((exact_bytes as f64 * 1.15).ceil() as usize).saturating_add(65_536);

    loop {
        ensure!(
            !cancel.is_cancelled() && started.elapsed() < MAX_SCAN_TIME,
            "loudness decode cancelled or timed out"
        );
        ensure!(
            output.as_file().metadata()?.len() <= max_bytes as u64,
            "unexpected loudness pcm size"
        );
        match super::backend::poll_pcm(&player, EVENT_POLL_SECS)? {
            Some(Event::FileLoaded) => {
                ensure!(
                    player.get_property_string("aid")? == track_str,
                    "audio track mismatch"
                );
                selected = true;
            }
            Some(Event::EndFile {
                reason,
                playlist_entry_id,
                error,
            }) if playlist_entry_id == entry => {
                ensure!(selected, "audio stream ended before load");
                check_audio_eof(reason, error)?;
                break;
            }
            Some(Event::Shutdown | Event::QueueOverflow) => {
                bail!("loudness decoder unavailable");
            }
            _ => {}
        }
    }
    drop(player);

    // The PCM driver opens its own handle. Read the original temporary file
    // in bounded blocks, even for a feature-length track.
    let mut file = output.as_file();
    let len = file.metadata()?.len();
    ensure!(
        len >= 2 && len <= max_bytes as u64,
        "invalid loudness pcm size"
    );
    let mut energy = vec![(0., 0); CURVE_POINTS];
    let mut buf = vec![0; 64 << 10];
    let total = len as usize / 2;
    let mut offset = 0;
    while offset < total {
        ensure!(!cancel.is_cancelled(), "loudness scan cancelled");
        let n = (total - offset).min(buf.len() / 2);
        file.read_exact(&mut buf[..2 * n])?;
        for (i, sample) in buf[..2 * n].as_chunks::<2>().0.iter().enumerate() {
            let bucket = ((offset + i) * CURVE_POINTS / expected_samples).min(CURVE_POINTS - 1);
            let value = f64::from(i16::from_le_bytes(*sample)) / 32768.;
            energy[bucket].0 += value * value;
            energy[bucket].1 += 1;
        }
        offset += n;
    }
    // A selected track can end before the video. Don't interpolate past it.
    energy.truncate(energy.partition_point(|&(_, count)| count != 0));
    Ok(energy)
}

fn open_sparse_session(input: &ScanInput, cancel: &CancelToken) -> Result<(SparseSession, bool)> {
    ensure!(!cancel.is_cancelled(), "loudness scan cancelled");
    let af = sparse_lavfi_graph();

    let mut player = Mpv::create()?;
    configure_headless_decoder(&mut player)?;
    for (key, value) in [
        ("ao", "null"),
        // A paused seek still primes the audio filter. Unbounded playback can
        // run to EOF while the caller yields between batches.
        ("pause", "yes"),
        ("hr-seek", "no"),
        ("demuxer-max-bytes", "256KiB"),
        ("demuxer-readahead-secs", "0.3"),
        ("af", af.as_str()),
    ] {
        player.set_option(key, value)?;
    }
    if matches!(input, ScanInput::Relay { .. }) {
        // libavformat's default multi-second stream analysis can exhaust
        // the first range before the first seek (e.g. 48 kHz PCM). The
        // foreground player already identified this track and its duration.
        player.set_option("demuxer-lavf-analyzeduration", "1")?;
    }
    player.initialize()?;
    player.observe_property(AF_META_PROP_ID, "af-metadata/loud", Format::Str)?;

    let (entry, track_str) = input.load(&player)?;
    let started = Instant::now();
    while started.elapsed() < OPEN_TIMEOUT {
        ensure!(!cancel.is_cancelled(), "loudness scan cancelled");
        match player.wait_event(EVENT_POLL_SECS) {
            Some(Event::FileLoaded) => {
                ensure!(
                    player.get_property_string("aid")? == track_str,
                    "audio track mismatch"
                );
                let seekable = player
                    .get_property_string("seekable")
                    .map(|v| v == "yes")
                    .unwrap_or(false);
                return Ok((
                    SparseSession {
                        player,
                        entry,
                        started: Instant::now(),
                    },
                    seekable,
                ));
            }
            Some(Event::EndFile {
                playlist_entry_id, ..
            }) if playlist_entry_id == entry => {
                bail!("audio stream ended before load");
            }
            Some(Event::Shutdown | Event::QueueOverflow) => {
                bail!("loudness decoder unavailable");
            }
            _ => {}
        }
    }
    bail!("loudness decoder open timed out")
}

fn wait_sparse_probe(
    session: &mut SparseSession,
    target: f64,
    cancel: &CancelToken,
) -> Result<ProbeOutcome> {
    let started = Instant::now();
    let mut saw_seek = false;
    let mut restart_at: Option<Instant> = None;

    while started.elapsed() < PROBE_TIMEOUT {
        ensure!(!cancel.is_cancelled(), "loudness scan cancelled");
        let poll = if restart_at.is_some() {
            META_POLL_SECS
        } else {
            EVENT_POLL_SECS
        };
        match session.player.wait_event(poll) {
            // FileLoaded can leave the initial PlaybackRestart in the queue.
            // Only the restart following our seek makes the filter sample usable.
            Some(Event::Seek) => {
                saw_seek = true;
                restart_at = None;
            }
            Some(Event::PlaybackRestart) if saw_seek => {
                restart_at = Some(Instant::now());
            }
            Some(Event::EndFile {
                reason,
                error,
                playlist_entry_id,
            }) if playlist_entry_id == session.entry => {
                return Ok(ProbeOutcome::EndFile { reason, error });
            }
            Some(Event::Shutdown | Event::QueueOverflow) => {
                bail!("loudness decoder unavailable");
            }
            _ => {}
        }
        if let Some(at) = restart_at {
            if let Some(sample) = read_probe_sample(&session.player, target) {
                return Ok(sample);
            }
            if at.elapsed() >= PROBE_META_WAIT {
                return Ok(ProbeOutcome::Skipped);
            }
        }
    }
    Ok(ProbeOutcome::Skipped)
}

fn read_probe_sample(player: &Mpv, fallback_pos: f64) -> Option<ProbeOutcome> {
    let meta = player.get_property_string("af-metadata/loud").ok()?;
    let rms = parse_af_metadata_rms(&meta)?;
    let pos = player
        .get_property_f64("time-pos")
        .ok()
        .filter(|t| t.is_finite() && *t >= 0.)
        .unwrap_or(fallback_pos);
    Some(ProbeOutcome::Sample { pos, rms })
}

fn parse_af_metadata_rms(json: &str) -> Option<f32> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let raw = value
        .get("lavfi.astats.Overall.RMS_level")?
        .as_str()?
        .trim();
    if raw.starts_with("-inf") || raw.eq_ignore_ascii_case("nan") {
        return Some(0.);
    }
    let db = raw.parse::<f64>().ok()?;
    if !db.is_finite() {
        return Some(0.);
    }
    Some(10_f64.powf((db / 20.).clamp(-120., 6.)) as f32)
}

pub(super) fn record_bucket(energy: &mut [(f64, u64)], rel_secs: f64, duration: f64, rms: f32) {
    if !rel_secs.is_finite() || !rms.is_finite() || duration <= 0. || energy.is_empty() {
        return;
    }
    let ratio = (rel_secs / duration).clamp(0., 1.);
    let bucket = ((ratio * energy.len() as f64) as usize).min(energy.len() - 1);
    let value = f64::from(rms.max(0.));
    energy[bucket].0 += value * value;
    energy[bucket].1 += 1;
}

/// Converts per-bucket squared energy to RMS, interpolating gaps between
/// sampled buckets. While a scan is still in progress (`!done`), buckets after
/// the last sampled bucket remain zero so the curve grows from left to right.
fn interpolate_energy(energy: &[(f64, u64)], done: bool) -> Vec<f32> {
    let mut out = vec![0_f32; energy.len()];
    let mut prev: Option<(usize, f32)> = None;
    for (index, &(sum, count)) in energy.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let rms = (sum / count as f64).sqrt() as f32;
        match prev {
            None => {
                for slot in &mut out[..=index] {
                    *slot = rms;
                }
            }
            Some((p_idx, p_rms)) => {
                let span = (index - p_idx) as f32;
                for (offset, slot) in out[p_idx + 1..=index].iter_mut().enumerate() {
                    let frac = (offset + 1) as f32 / span;
                    *slot = p_rms + (rms - p_rms) * frac;
                }
            }
        }
        prev = Some((index, rms));
    }
    if done && let Some((last_idx, last_rms)) = prev {
        for slot in &mut out[last_idx + 1..] {
            *slot = last_rms;
        }
    }
    out
}

/// Five-tap smoothing shared by scanned loudness and plugin heat.
pub fn smooth_curve(samples: &[f32]) -> Vec<f32> {
    const WEIGHTS: [f32; 5] = [1., 2., 3., 2., 1.];
    (0..samples.len())
        .map(|center| {
            let (mut sum, mut total) = (0., 0.);
            for (offset, weight) in WEIGHTS.iter().enumerate() {
                if let Some(value) = (center + offset)
                    .checked_sub(2)
                    .and_then(|index| samples.get(index))
                {
                    sum += value * weight;
                    total += weight;
                }
            }
            sum / total
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(path: &Path, secs: u32, sample: impl Fn(u32) -> i16) {
        let bytes = secs * 32_000;
        let mut data = b"RIFF".to_vec();
        data.extend_from_slice(&(bytes + 36).to_le_bytes());
        data.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        data.extend_from_slice(&16_000u32.to_le_bytes());
        data.extend_from_slice(&32_000u32.to_le_bytes());
        data.extend_from_slice(b"\x02\0\x10\0data");
        data.extend_from_slice(&bytes.to_le_bytes());
        for index in 0..secs * 16_000 {
            data.extend_from_slice(&sample(index).to_le_bytes());
        }
        std::fs::write(path, data).unwrap();
    }

    fn tone(index: u32, amplitude: i16) -> i16 {
        if (index / 20).is_multiple_of(2) {
            amplitude
        } else {
            -amplitude
        }
    }

    #[test]
    fn fast_wav_scan_follows_loudness_steps_and_honours_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steps.wav");
        // Quiet for the first 300s and 4x louder for the final 100s.
        wav(&path, 400, |i| {
            tone(i, if i < 300 * 16_000 { 3_000 } else { 12_000 })
        });
        let key = LoudnessKey::read(&path, 1).unwrap();
        let mut scan = LoudnessScan::new(key.clone(), 400.).unwrap();
        let cancel = CancelToken::default();
        // Pure-Rust WAV fast path completes in a single step without libmpv.
        assert!(scan.step(&cancel).unwrap());
        let full = scan.curve().unwrap();
        assert_eq!(full.len(), CURVE_POINTS);
        assert!((full[50] - 0.25).abs() < 0.03, "{}", full[50]);
        assert!(full[230] > 0.95, "{}", full[230]);

        cancel.cancel();
        let mut stopped = LoudnessScan::new(key, 400.).unwrap();
        assert!(stopped.step(&cancel).is_err());
    }

    #[test]
    fn pcm_track_survives_until_the_reader_handles_unload() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("short.wav");
        wav(&path, 1, |i| tone(i, 12_000));
        let mut player = Mpv::create()?;
        configure_headless_decoder(&mut player)?;
        super::super::backend::initialize_pcm_output(
            &mut player,
            &dir.path().join("out.pcm"),
            8_000,
        )?;
        player.loadfile_with_options(path.to_str().unwrap(), "replace", &[("aid", "1")])?;

        // Model a reader delayed until decoding has finished, without a timing race.
        let started = Instant::now();
        let mut loaded = false;
        while started.elapsed() < OPEN_TIMEOUT {
            match player.wait_event(EVENT_POLL_SECS) {
                Some(Event::FileLoaded) => loaded = true,
                Some(Event::Hook { id, .. }) => {
                    let track = player.get_property_string("aid");
                    let duration = player.get_property_f64("duration");
                    // SAFETY: This event came from this decoder and is continued once.
                    unsafe { player.continue_hook(id)? };
                    assert!(loaded);
                    assert_eq!(track?, "1");
                    assert!((duration? - 1.).abs() < 0.01);
                    return Ok(());
                }
                Some(Event::EndFile { .. }) => bail!("PCM file unloaded before metadata was read"),
                _ => {}
            }
        }
        bail!("missing PCM unload hook")
    }

    #[test]
    fn linear_decode_keeps_the_timeline_silent_after_the_audio_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short-track.wav");
        wav(&path, 8, |i| tone(i, 12_000));
        let key = LoudnessKey::read(&path, 1).unwrap();
        // Model the linear fallback for an 8 s track on a 16 s movie timeline.
        let mut scan = LoudnessScan::new(key, 16.).unwrap();
        scan.tried_fast_path = true;
        assert!(scan.step(&CancelToken::default()).unwrap());
        let curve = scan.curve().unwrap();
        assert_eq!(curve.len(), CURVE_POINTS);
        assert!(curve[120] > 0.9);
        assert!(curve[136..].iter().all(|&value| value == 0.));
    }

    #[test]
    fn sparse_failures_after_a_sample_keep_the_tail_unscanned_and_allow_retry() {
        let key = LoudnessKey {
            path: PathBuf::from("partial.mov"),
            track: 1,
            bytes: LINEAR_SCAN_MAX_BYTES + 1,
            modified: None,
        };
        let cancel = CancelToken::default();
        let mut scan = LoudnessScan::new(key, 120.).unwrap();
        record_bucket(&mut scan.energy, 10., scan.duration, 0.5);
        for failure in [
            Err(anyhow::anyhow!("seek failed")),
            check_audio_eof(EndReason::Error, -1),
            check_audio_eof(EndReason::Stop, 0),
            check_audio_eof(EndReason::Eof, -1),
        ] {
            assert!(scan.finish_or_fallback_sparse(1, failure, &cancel).is_err());
            let partial = scan.curve().unwrap();
            assert!(partial[20] > 0.9);
            assert_eq!(partial[21], 1.);
            assert!(partial[22..].iter().all(|&value| value == 0.));
        }
        assert!(
            scan.finish_or_fallback_sparse(1, check_audio_eof(EndReason::Eof, 0), &cancel)
                .unwrap()
        );
        assert!(scan.curve().unwrap()[230] > 0.9);
    }

    #[test]
    fn mpv_sparse_fallback_progresses_in_batches_with_concurrent_mpv_instance() {
        // Keep another live Mpv handle open (simulating active main playback)
        // to prove per-instance isolation without global av_log contention.
        let mut live_player = Mpv::create().unwrap();
        configure_headless_decoder(&mut live_player).unwrap();
        live_player.set_option("ao", "null").unwrap();
        live_player.initialize().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sparse_steps.wav");
        wav(&path, 120, |i| {
            tone(i, if i < 80 * 16_000 { 3_000 } else { 12_000 })
        });
        let key = LoudnessKey::read(&path, 1).unwrap();
        let mut scan = LoudnessScan::new(key, 120.).unwrap();
        // Force the libmpv sparse fallback path explicitly.
        scan.tried_fast_path = true;
        scan.mode = ScanMode::Sparse {
            total_probes: sparse_probe_count(120.),
            next_probe: 0,
            probe_hits: 0,
        };
        let cancel = CancelToken::default();

        assert!(!scan.step(&cancel).unwrap());
        let partial = scan.curve().unwrap();
        assert!(partial[10] > 0.95, "{}", partial[10]);
        assert_eq!(partial[230], 0.);

        // Match the UI's pause between batches. The decoder must stay at
        // the last probe until another seek, even if the caller is delayed.
        let player = &scan.sparse_session.as_ref().unwrap().player;
        let position = player.get_property_f64("time-pos").unwrap();
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(player.get_property_f64("time-pos").unwrap(), position);

        while !scan.step(&cancel).unwrap() {}
        assert!(scan.energy[220..].iter().any(|&(_, count)| count > 0));
        let full = scan.curve().unwrap();
        assert_eq!(full.len(), CURVE_POINTS);
        assert!((full[40] - 0.25).abs() < 0.05, "{}", full[40]);
        assert!(full[220] > 0.95, "{}", full[220]);
        drop(live_player);
    }

    #[test]
    fn silence_and_unsuitable_sources_have_no_curve() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("silent.wav");
        wav(&path, 6, |_| 0);
        let key = LoudnessKey::read(&path, 1).unwrap();
        let mut scan = LoudnessScan::new(key.clone(), 6.).unwrap();
        while !scan.step(&CancelToken::default()).unwrap() {}
        assert!(scan.curve().is_none());

        for duration in [f64::NAN, 0., 1., MAX_DURATION_SECS + 1.] {
            assert!(LoudnessScan::new(key.clone(), duration).is_none());
        }
        assert!(LoudnessKey::read(&path, 0).is_none());
        assert!(LoudnessKey::read(dir.path(), 1).is_none());
        assert!(LoudnessKey::read(Path::new("relative.wav"), 1).is_none());
        let large = dir.path().join("large.mkv");
        std::fs::File::create(&large)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(LoudnessKey::read(&large, 1).is_none());
    }

    #[test]
    fn replaced_file_gets_a_new_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        wav(&path, 1, |_| 0);
        let before = LoudnessKey::read(&path, 1).unwrap();
        assert_eq!(LoudnessKey::read(&path, 1), Some(before.clone()));
        assert_ne!(LoudnessKey::read(&path, 2), Some(before.clone()));
        wav(&path, 2, |_| 0);
        assert_ne!(LoudnessKey::read(&path, 1), Some(before));
    }

    #[test]
    fn af_metadata_parser_handles_db_silence_and_invalid_json() {
        assert_eq!(
            parse_af_metadata_rms(r#"{"lavfi.astats.Overall.RMS_level":"-inf"}"#),
            Some(0.)
        );
        assert_eq!(
            parse_af_metadata_rms(r#"{"lavfi.astats.Overall.RMS_level":"nan"}"#),
            Some(0.)
        );
        let rms = parse_af_metadata_rms(r#"{"lavfi.astats.Overall.RMS_level":"-20.000000"}"#)
            .expect("valid rms");
        assert!((rms - 0.1).abs() < 1e-4, "{rms}");
        assert_eq!(parse_af_metadata_rms(r#"{}"#), None);
        assert_eq!(parse_af_metadata_rms("not json"), None);
    }

    #[test]
    fn relay_scan_cost_depends_on_transfer_and_pcm_size() {
        for duration in [899., 900., 901., 1643.] {
            assert!(!LoudnessScan::relay_needs_probes(24 << 20, duration));
        }
        assert!(LoudnessScan::relay_needs_probes(1 << 30, 600.));
        assert!(LoudnessScan::relay_needs_probes(24 << 20, 7200.));
        let cancel = CancelToken::default();
        for url in [
            "file:///clip",
            "https://example.org/v2/a",
            "http://127.0.0.1/a",
        ] {
            assert!(LoudnessScan::relay_curve(url, 1, 1643., 1000, &cancel).is_none());
        }
    }

    #[test]
    fn incomplete_relay_probes_never_become_a_full_curve_or_a_linear_retry() {
        let cancel = CancelToken::default();
        let mut scan = LoudnessScan::start(
            ScanInput::Relay {
                url: "http://127.0.0.1/v2/test".into(),
                track: 1,
                bytes: 150 << 20,
            },
            7200.,
            ScanMode::Sparse {
                total_probes: 64,
                next_probe: 0,
                probe_hits: 0,
            },
        );
        assert!(!scan.input.can_retry_linearly());
        // Even a clean EOF halfway through must not paint over the unvisited tail.
        scan.energy[..CURVE_POINTS / 2].fill((0.5, 1));
        assert!(scan.finish_or_fallback_sparse(32, Ok(()), &cancel).is_err());
        assert!(!scan.done);
        assert_eq!(*scan.curve().unwrap().last().unwrap(), 0.);
    }

    #[test]
    fn mode_selection_and_interpolation_preserve_progressive_tail() {
        assert_eq!(choose_scan_mode(10 * 1024 * 1024, 240.), ScanMode::Linear);
        assert_eq!(choose_scan_mode(500 * 1024 * 1024, 30.), ScanMode::Linear);
        assert!(matches!(
            choose_scan_mode(100 * 1024 * 1024, 1800.),
            ScanMode::Sparse { .. }
        ));
        assert!(matches!(
            choose_scan_mode(20 * 1024 * 1024, 7200.),
            ScanMode::Sparse { .. }
        ));

        let mut energy = vec![(0., 0); 8];
        energy[1] = (0.04, 1); // rms = 0.2
        energy[5] = (0.36, 1); // rms = 0.6
        let partial = interpolate_energy(&energy, false);
        assert!((partial[0] - 0.2).abs() < 1e-6);
        assert!((partial[3] - 0.4).abs() < 1e-6);
        assert!((partial[5] - 0.6).abs() < 1e-6);
        assert_eq!(partial[6], 0.);
        assert_eq!(partial[7], 0.);

        let done = interpolate_energy(&energy, true);
        assert!((done[6] - 0.6).abs() < 1e-6);
        assert!((done[7] - 0.6).abs() < 1e-6);
    }

    #[test]
    fn smoothing_keeps_level_and_softens_spikes() {
        assert!(smooth_curve(&[]).is_empty());
        for value in smooth_curve(&[0.5; 8]) {
            assert!((value - 0.5).abs() < 1e-6);
        }
        let spike = smooth_curve(&[0., 0., 0., 1., 0., 0., 0.]);
        assert!(spike[3] < 0.4 && spike[2] > 0. && spike[0] == 0.);
    }

    #[test]
    fn fast_flac_decoder_handles_verbatim_constant_and_seektable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steps.flac");
        // Build a valid 16kHz mono 16-bit FLAC (16s = 62 frames of 4096 samples)
        // with quiet first half (amplitude 3000) and loud second half (12000).
        let sr = 16_000u32;
        let bs = 4096u16;
        let n_frames = 64u64;
        let total_samples = n_frames * u64::from(bs);
        let mut out = b"fLaC".to_vec();
        // STREAMINFO (last block = 0x80, len = 34)
        out.extend_from_slice(&[0x80, 0, 0, 34]);
        let mut si = [0u8; 34];
        si[0..2].copy_from_slice(&bs.to_be_bytes());
        si[2..4].copy_from_slice(&bs.to_be_bytes());
        let packed = (u64::from(sr) << 44) | (15u64 << 36) | total_samples;
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&si);

        for fi in 0..n_frames {
            // Fixed blocksize (0xFF 0xF8), bs=4096 (0xC) + sr=16000 (0x5), mono 16-bit (0x08).
            let mut hdr = vec![0xFF, 0xF8, 0xC5, 0x08];
            // UTF-8 coded frame index (< 128 -> 1 byte)
            hdr.push(fi as u8);
            let mut crc = 0u8;
            for &b in &hdr {
                crc ^= b;
                for _ in 0..8 {
                    crc = if (crc & 0x80) != 0 {
                        (crc << 1) ^ 0x07
                    } else {
                        crc << 1
                    };
                }
            }
            hdr.push(crc);
            out.extend_from_slice(&hdr);
            let amp: i16 = if fi < 32 { 3_000 } else { 12_000 };
            // VERBATIM subframe (0x02) + 4096 big-endian i16 samples
            out.push(0x02);
            for s in 0..bs as u32 {
                let sample = if (s / 16).is_multiple_of(2) {
                    amp
                } else {
                    -amp
                };
                out.extend_from_slice(&sample.to_be_bytes());
            }
            out.extend_from_slice(&[0, 0]); // CRC-16 placeholder (not required for RMS decode)
        }
        std::fs::write(&path, out).unwrap();

        let key = LoudnessKey::read(&path, 1).unwrap();
        let dur = total_samples as f64 / f64::from(sr);
        let mut scan = LoudnessScan::new(key, dur).unwrap();
        assert!(scan.step(&CancelToken::default()).unwrap());
        let curve = scan.curve().unwrap();
        assert!((curve[40] - 0.25).abs() < 0.03, "{}", curve[40]);
        assert!(curve[200] > 0.95, "{}", curve[200]);
    }

    #[test]
    fn fast_mkv_scanner_skips_video_payloads_and_reads_audio_steps() {
        fn ebml_vint(n: usize) -> Vec<u8> {
            if n < 0x7F {
                vec![0x80 | n as u8]
            } else if n < 0x3FFF {
                ((0x4000 | n) as u16).to_be_bytes().to_vec()
            } else {
                let b = ((0x20_0000 | n) as u32).to_be_bytes();
                b[1..].to_vec()
            }
        }
        fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
            let mut v = id.to_vec();
            v.extend_from_slice(&ebml_vint(body.len()));
            v.extend_from_slice(body);
            v
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video_audio.mkv");
        let ebml = el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska"));
        let info = el(
            &[0x15, 0x49, 0xA9, 0x66],
            &el(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes()),
        );
        let v_track = el(
            &[0xAE],
            &[
                el(&[0xD7], &[1]),
                el(&[0x83], &[1]),
                el(&[0x86], b"V_MPEG4/ISO/AVC"),
            ]
            .concat(),
        );
        let a_track = el(
            &[0xAE],
            &[
                el(&[0xD7], &[2]),
                el(&[0x83], &[2]),
                el(&[0x86], b"A_PCM/INT/LIT"),
                el(&[0xE1], &el(&[0x62, 0x64], &[16])),
            ]
            .concat(),
        );
        let tracks = el(&[0x16, 0x54, 0xAE, 0x6B], &[v_track, a_track].concat());

        // Build 12 clusters (12s total) each containing a 64 KiB dummy video block + PCM audio block.
        let mut clusters = Vec::new();
        let mut cue_offsets = Vec::new();
        let video_payload = vec![0xAAu8; 32 * 1024];
        let mut video_sb = vec![0x81, 0, 0, 0x80];
        video_sb.extend_from_slice(&video_payload);
        let video_el = el(&[0xA3], &video_sb);

        let seekhead_reserved = 32usize;
        let clusters_base = seekhead_reserved + info.len() + tracks.len();
        for sec in 0u32..12 {
            cue_offsets.push((sec * 1000, clusters_base + clusters.len()));
            let amp: i16 = if sec < 6 { 3_000 } else { 12_000 };
            let mut audio_sb = vec![0x82, 0, 0, 0x80];
            for i in 0..1024u32 {
                let s = if (i / 16).is_multiple_of(2) {
                    amp
                } else {
                    -amp
                };
                audio_sb.extend_from_slice(&s.to_le_bytes());
            }
            let c_body = [
                el(&[0xE7], &(sec * 1000).to_be_bytes()),
                video_el.clone(),
                el(&[0xA3], &audio_sb),
            ]
            .concat();
            clusters.extend_from_slice(&el(&[0x1F, 0x43, 0xB6, 0x75], &c_body));
        }

        let cues_rel = clusters_base + clusters.len();
        let mut cues_body = Vec::new();
        for (ts_ms, cl_pos) in cue_offsets {
            let cp = el(
                &[0xBB],
                &[
                    el(&[0xB3], &ts_ms.to_be_bytes()),
                    el(&[0xB7], &el(&[0xF1], &(cl_pos as u32).to_be_bytes())),
                ]
                .concat(),
            );
            cues_body.extend_from_slice(&cp);
        }
        let cues = el(&[0x1C, 0x53, 0xBB, 0x6B], &cues_body);

        let seek_cues = el(
            &[0x4D, 0xBB],
            &[
                el(&[0x53, 0xAB], &[0x1C, 0x53, 0xBB, 0x6B]),
                el(&[0x53, 0xAC], &(cues_rel as u32).to_be_bytes()),
            ]
            .concat(),
        );
        let mut sh = el(&[0x11, 0x4D, 0x9B, 0x74], &seek_cues);
        let pad_len = seekhead_reserved - sh.len() - 2;
        sh.push(0xEC);
        sh.push(0x80 | pad_len as u8);
        sh.extend(std::iter::repeat_n(0u8, pad_len));

        let seg_body = [sh, info, tracks, clusters, cues].concat();
        let mut file_bytes = ebml;
        file_bytes.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
        let seg_sz = 0x0100_0000_0000_0000u64 | seg_body.len() as u64;
        file_bytes.extend_from_slice(&seg_sz.to_be_bytes());
        file_bytes.extend_from_slice(&seg_body);
        std::fs::write(&path, file_bytes).unwrap();

        let key = LoudnessKey::read(&path, 1).unwrap();
        let mut scan = LoudnessScan::new(key, 12.).unwrap();
        assert!(scan.step(&CancelToken::default()).unwrap());
        let curve = scan.curve().unwrap();
        assert!((curve[40] - 0.25).abs() < 0.05, "{}", curve[40]);
        assert!(curve[200] > 0.95, "{}", curve[200]);
    }
}
