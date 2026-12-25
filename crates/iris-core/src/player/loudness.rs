//! Loudness curve of a local media file, drawn above the timeline.
//!
//! One uninterrupted decode of a two-hour track peaks above 400 MB in libmpv, so
//! the scan walks the track in bounded segments and can be shown or cancelled
//! between them.
use super::audio_segment;
use anyhow::{Context, Result, ensure};
use iris_base::rt::CancelToken;
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Evenly spaced samples of a timeline curve.
pub const CURVE_POINTS: usize = 256;
const SAMPLE_RATE: f64 = 16_000.;
const SEGMENT_SECS: f64 = 300.;
const MIN_DURATION_SECS: f64 = 5.;
const MAX_DURATION_SECS: f64 = 4. * 3600.;
/// A scan reads the whole container, video included.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Peak RMS below about -60 dBFS is treated as silence instead of amplified noise.
const SILENCE_RMS: f32 = 0.001;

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

/// Incremental scan. Call [`Self::step`] off the UI thread until it returns `true`.
pub struct LoudnessScan {
    key: LoudnessKey,
    duration: f64,
    next: f64,
    energy: Vec<(f64, u64)>,
}

impl LoudnessScan {
    pub fn new(key: LoudnessKey, duration: f64) -> Option<Self> {
        (duration.is_finite() && (MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&duration)).then(
            || Self {
                key,
                duration,
                next: 0.,
                energy: vec![(0., 0); CURVE_POINTS],
            },
        )
    }

    /// Decodes the next segment and reports whether the whole track is covered.
    pub fn step(&mut self, cancel: &CancelToken) -> Result<bool> {
        let start = self.next;
        let length = (self.duration - start).min(SEGMENT_SECS);
        ensure!(length > 0., "loudness scan already finished");
        let pcm = audio_segment(&self.key.path, self.key.track, start, length, cancel)
            .context("loudness segment")?;
        for (index, sample) in pcm.as_chunks::<2>().0.iter().enumerate() {
            let at = (start + index as f64 / SAMPLE_RATE) / self.duration;
            let bucket = ((at * CURVE_POINTS as f64) as usize).min(CURVE_POINTS - 1);
            let value = f64::from(i16::from_le_bytes(*sample)) / 32768.;
            self.energy[bucket].0 += value * value;
            self.energy[bucket].1 += 1;
        }
        self.next = start + length;
        // A sub-second tail would only decode encoder padding.
        Ok(self.duration - self.next < 1.)
    }

    /// The curve so far, scaled to its own peak. Unscanned parts stay at zero;
    /// `None` when everything heard so far is silent.
    pub fn curve(&self) -> Option<Vec<f32>> {
        let rms: Vec<f32> = self
            .energy
            .iter()
            .map(|(sum, count)| {
                if *count == 0 {
                    0.
                } else {
                    (sum / *count as f64).sqrt() as f32
                }
            })
            .collect();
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
    fn scan_follows_loudness_across_segments_and_honours_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steps.wav");
        // Quiet for the first segment and loud after it.
        wav(&path, 400, |i| {
            tone(i, if i < 300 * 16_000 { 3_000 } else { 12_000 })
        });
        let key = LoudnessKey::read(&path, 1).unwrap();
        let mut scan = LoudnessScan::new(key.clone(), 400.).unwrap();
        let cancel = CancelToken::default();
        assert!(!scan.step(&cancel).unwrap());
        let partial = scan.curve().unwrap();
        assert!(partial[50] > 0.95, "{}", partial[50]);
        assert_eq!(partial[230], 0.);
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
    fn silence_and_unsuitable_sources_have_no_curve() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("silent.wav");
        wav(&path, 6, |_| 0);
        let key = LoudnessKey::read(&path, 1).unwrap();
        let mut scan = LoudnessScan::new(key.clone(), 6.).unwrap();
        assert!(scan.step(&CancelToken::default()).unwrap());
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
    fn smoothing_keeps_level_and_softens_spikes() {
        assert!(smooth_curve(&[]).is_empty());
        for value in smooth_curve(&[0.5; 8]) {
            assert!((value - 0.5).abs() < 1e-6);
        }
        let spike = smooth_curve(&[0., 0., 0., 1., 0., 0., 0.]);
        assert!(spike[3] < 0.4 && spike[2] > 0. && spike[0] == 0.);
    }
}
