//! Loudness curve of a local media file, drawn above the timeline.
//!
//! All decoding is strictly per-instance isolated (no process-global FFmpeg
//! log hooks), so background scans coexist safely with active playback and
//! concurrent test threads:
//! - Short/small local tracks (`<= 32 MiB` and `<= 15 min`, or `< 60 s`) run
//!   one low-rate (`4–8 kHz`) mono PCM pass through a single `libmpv` instance
//!   into a bounded private temporary file removed on drop.
//! - Long audio tracks and large video containers run monotonic forward
//!   keyframe-seek probes on a single persistent `libmpv` instance (`ao=null`,
//!   `ao-null-untimed=yes`, `hr-seek=no`), reading per-instance `astats` RMS
//!   metadata from `af-metadata/loud` with zero temporary writes and bounded
//!   container I/O.

use crate::fs_util;
use anyhow::{Context, Result, bail, ensure};
use iris_base::rt::CancelToken;
use iris_mpv::{EndReason, Event, Format, Mpv};
use std::{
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
const LINEAR_SCAN_MAX_SECS: f64 = 15. * 60.;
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

struct SparseSession {
    player: Mpv,
    entry: i64,
    started: Instant,
}

/// Incremental scan. Call [`Self::step`] off the UI thread until it returns `true`.
pub struct LoudnessScan {
    key: LoudnessKey,
    duration: f64,
    mode: ScanMode,
    sparse_session: Option<SparseSession>,
    energy: Vec<(f64, u64)>,
    done: bool,
}

impl LoudnessScan {
    pub fn new(key: LoudnessKey, duration: f64) -> Option<Self> {
        (duration.is_finite() && (MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&duration)).then(
            || {
                let mode = choose_scan_mode(key.bytes, duration);
                Self {
                    key,
                    duration,
                    mode,
                    sparse_session: None,
                    energy: vec![(0., 0); CURVE_POINTS],
                    done: false,
                }
            },
        )
    }

    /// Runs the next bounded slice of the scan and reports whether the whole
    /// track is covered.
    pub fn step(&mut self, cancel: &CancelToken) -> Result<bool> {
        ensure!(!self.done, "loudness scan already finished");
        ensure!(!cancel.is_cancelled(), "loudness scan cancelled");

        match self.mode {
            ScanMode::Linear => self.run_linear(cancel),
            ScanMode::Sparse { .. } => self.step_sparse(cancel),
        }
    }

    /// The curve so far, scaled to its own peak. Unscanned parts stay at zero;
    /// `None` when everything heard so far is silent.
    pub fn curve(&self) -> Option<Vec<f32>> {
        let rms = interpolate_energy(&self.energy, self.done);
        let mut curve = smooth_curve(&rms);
        let peak = curve.iter().copied().fold(0., f32::max);
        if peak < SILENCE_RMS {
            return None;
        }
        for value in &mut curve {
            *value /= peak;
        }
        Some(curve)
    }

    fn run_linear(&mut self, cancel: &CancelToken) -> Result<bool> {
        let sample_rate = linear_sample_rate(self.duration);
        let pcm = decode_linear_pcm(
            &self.key.path,
            self.key.track,
            self.duration,
            sample_rate,
            cancel,
        )
        .context("linear loudness decode")?;
        let sample_rate_f = f64::from(sample_rate);
        for (index, sample) in pcm.as_chunks::<2>().0.iter().enumerate() {
            let at = (index as f64 / sample_rate_f / self.duration).clamp(0., 1.);
            let bucket = ((at * CURVE_POINTS as f64) as usize).min(CURVE_POINTS - 1);
            let value = f64::from(i16::from_le_bytes(*sample)) / 32768.;
            self.energy[bucket].0 += value * value;
            self.energy[bucket].1 += 1;
        }
        self.done = true;
        Ok(true)
    }

    fn ensure_sparse_session(&mut self, cancel: &CancelToken) -> Result<bool> {
        if self.sparse_session.is_some() {
            return Ok(true);
        }
        let (session, seekable) = open_sparse_session(&self.key.path, self.key.track, cancel)
            .context("open sparse loudness decoder")?;
        if !seekable {
            drop(session);
            if self.key.bytes <= LINEAR_FALLBACK_MAX_BYTES {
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
            if session
                .player
                .command(&["seek", &target_str, "absolute+keyframes"])
                .is_err()
            {
                return self.finish_or_fallback_sparse(probe_hits, cancel);
            }

            match wait_sparse_probe(session, target, cancel)? {
                ProbeOutcome::Sample { pos, rms } => {
                    record_bucket(&mut self.energy, pos, self.duration, rms);
                    probe_hits += 1;
                }
                ProbeOutcome::Skipped => {}
                ProbeOutcome::Eof => {
                    return self.finish_or_fallback_sparse(probe_hits, cancel);
                }
            }

            next_probe += 1;
            if next_probe == 3 && probe_hits == 0 {
                return self.finish_or_fallback_sparse(0, cancel);
            }
        }

        self.mode = ScanMode::Sparse {
            total_probes,
            next_probe,
            probe_hits,
        };
        if next_probe >= total_probes {
            self.sparse_session = None;
            self.done = true;
            ensure!(probe_hits > 0, "sparse loudness scan collected no samples");
            return Ok(true);
        }
        Ok(false)
    }

    fn finish_or_fallback_sparse(
        &mut self,
        probe_hits: usize,
        cancel: &CancelToken,
    ) -> Result<bool> {
        self.sparse_session = None;
        if probe_hits > 0 {
            self.done = true;
            return Ok(true);
        }
        if self.key.bytes <= LINEAR_FALLBACK_MAX_BYTES {
            self.mode = ScanMode::Linear;
            self.energy.fill((0., 0));
            return self.run_linear(cancel);
        }
        bail!("loudness seek probes failed");
    }
}

enum ProbeOutcome {
    Sample { pos: f64, rms: f32 },
    Skipped,
    Eof,
}

fn sparse_probe_count(duration: f64) -> usize {
    ((duration / SPARSE_MIN_SPACING_SECS).floor() as usize)
        .clamp(SPARSE_MIN_PROBES, SPARSE_MAX_PROBES)
}

fn choose_scan_mode(bytes: u64, duration: f64) -> ScanMode {
    if duration >= SPARSE_MIN_DURATION_SECS
        && (bytes > LINEAR_SCAN_MAX_BYTES || duration > LINEAR_SCAN_MAX_SECS)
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

fn decode_linear_pcm(
    path: &Path,
    track: i64,
    duration: f64,
    sample_rate: u32,
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    ensure!(
        path.is_absolute() && path.is_file() && track > 0 && !cancel.is_cancelled(),
        "invalid loudness source"
    );
    let source = path.to_str().context("invalid path")?;
    let output = tempfile::NamedTempFile::new()?;
    let output_path = output.path().to_str().context("invalid temp path")?;
    let sr_str = sample_rate.to_string();
    let swr_opts = format!("filter_size={RESAMPLE_FILTER_SIZE},linear_interp=1");

    let mut player = Mpv::create()?;
    configure_headless_decoder(&mut player)?;
    for (key, value) in [
        ("ao", "pcm"),
        ("ao-pcm-waveheader", "no"),
        ("ao-pcm-file", output_path),
        ("audio-format", "s16"),
        ("audio-channels", "mono"),
        ("audio-samplerate", sr_str.as_str()),
        ("audio-swresample-o", swr_opts.as_str()),
        ("demuxer-max-bytes", "512KiB"),
        ("demuxer-readahead-secs", "1"),
    ] {
        player.set_option(key, value)?;
    }
    player.initialize()?;

    let track_str = track.to_string();
    let entry = player.loadfile_with_options(source, "replace", &[("aid", track_str.as_str())])?;
    let started = Instant::now();
    let mut selected = false;
    let exact_bytes = (duration * f64::from(sample_rate)).round() as usize * 2;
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
        match player.wait_event(EVENT_POLL_SECS) {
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
                ensure!(
                    selected && reason == EndReason::Eof && error >= 0,
                    "audio decode failed"
                );
                break;
            }
            Some(Event::Shutdown | Event::QueueOverflow) => {
                bail!("loudness decoder unavailable");
            }
            _ => {}
        }
    }
    drop(player);

    let mut pcm = fs_util::read_regular_file_bounded(output.path(), max_bytes)?
        .context("missing loudness pcm")?;
    if !pcm.len().is_multiple_of(2) {
        pcm.pop();
    }
    ensure!(
        !cancel.is_cancelled() && !pcm.is_empty(),
        "empty loudness pcm"
    );
    Ok(pcm)
}

fn open_sparse_session(
    path: &Path,
    track: i64,
    cancel: &CancelToken,
) -> Result<(SparseSession, bool)> {
    ensure!(
        path.is_absolute() && path.is_file() && track > 0 && !cancel.is_cancelled(),
        "invalid loudness source"
    );
    let source = path.to_str().context("invalid path")?;
    let af = sparse_lavfi_graph();

    let mut player = Mpv::create()?;
    configure_headless_decoder(&mut player)?;
    for (key, value) in [
        ("ao", "null"),
        ("ao-null-untimed", "yes"),
        ("hr-seek", "no"),
        ("demuxer-max-bytes", "256KiB"),
        ("demuxer-readahead-secs", "0.3"),
        ("af", af.as_str()),
    ] {
        player.set_option(key, value)?;
    }
    player.initialize()?;
    player.observe_property(AF_META_PROP_ID, "af-metadata/loud", Format::Str)?;

    let track_str = track.to_string();
    let entry = player.loadfile_with_options(source, "replace", &[("aid", track_str.as_str())])?;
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
    let mut restart_at: Option<Instant> = None;

    while started.elapsed() < PROBE_TIMEOUT {
        ensure!(!cancel.is_cancelled(), "loudness scan cancelled");
        let poll = if restart_at.is_some() {
            META_POLL_SECS
        } else {
            EVENT_POLL_SECS
        };
        match session.player.wait_event(poll) {
            Some(Event::PlaybackRestart) => {
                restart_at = Some(Instant::now());
                if let Some(sample) = read_probe_sample(&session.player, target) {
                    return Ok(sample);
                }
            }
            Some(Event::PropertyChange {
                id: AF_META_PROP_ID,
                ..
            }) if restart_at.is_some() => {
                if let Some(sample) = read_probe_sample(&session.player, target) {
                    return Ok(sample);
                }
            }
            Some(Event::EndFile {
                playlist_entry_id, ..
            }) if playlist_entry_id == session.entry => {
                return Ok(ProbeOutcome::Eof);
            }
            Some(Event::Shutdown | Event::QueueOverflow) => {
                bail!("loudness decoder unavailable");
            }
            _ => {
                if let Some(at) = restart_at {
                    if let Some(sample) = read_probe_sample(&session.player, target) {
                        return Ok(sample);
                    }
                    if at.elapsed() >= PROBE_META_WAIT {
                        return Ok(ProbeOutcome::Skipped);
                    }
                }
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

fn record_bucket(energy: &mut [(f64, u64)], rel_secs: f64, duration: f64, rms: f32) {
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
    fn scan_follows_loudness_steps_and_honours_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steps.wav");
        // Quiet for the first 300s and 4x louder for the final 100s.
        wav(&path, 400, |i| {
            tone(i, if i < 300 * 16_000 { 3_000 } else { 12_000 })
        });
        let key = LoudnessKey::read(&path, 1).unwrap();
        let mut scan = LoudnessScan::new(key.clone(), 400.).unwrap();
        let cancel = CancelToken::default();
        while !scan.step(&cancel).unwrap() {}
        let full = scan.curve().unwrap();
        assert_eq!(full.len(), CURVE_POINTS);
        assert!((full[50] - 0.25).abs() < 0.03, "{}", full[50]);
        assert!(full[230] > 0.95, "{}", full[230]);

        cancel.cancel();
        let mut stopped = LoudnessScan::new(key, 400.).unwrap();
        assert!(stopped.step(&cancel).is_err());
    }

    #[test]
    fn sparse_scan_progresses_in_batches_with_concurrent_mpv_instance() {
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

        while !scan.step(&cancel).unwrap() {}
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
}
