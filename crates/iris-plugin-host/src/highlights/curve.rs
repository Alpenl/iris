//! The host and seek surface consume the same 256-slot curve. Locations are
//! content milliseconds, never frame numbers or percentages of a live window.
use iris_api::v2::{
    ErrorCode,
    enhance::{ActivitySample, HeatRange},
};

pub(super) const SLOTS: usize = 256;
const MAX_MS: u64 = 7 * 86_400_000;
const MIN_SPACING_MS: u64 = 2_000;

pub(super) struct Curve {
    pub samples: [f32; SLOTS],
    pub peaks: Vec<u64>,
}

fn slot(ms: u64, duration: u64) -> usize {
    (u128::from(ms) * SLOTS as u128 / u128::from(duration)) as usize
}

impl Curve {
    pub fn audience(
        duration: u64,
        heat: &[HeatRange],
        activity: &[ActivitySample],
    ) -> Result<Option<Self>, ErrorCode> {
        if duration == 0 {
            return Ok(None);
        }
        if heat.len() > SLOTS || activity.len() > SLOTS {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut native = [0_f32; SLOTS];
        let mut last = 0;
        for range in heat {
            let (start, end) = (range.start_ms.0, range.end_ms.0);
            if start < last || start >= end || end > MAX_MS || range.intensity > 100 {
                return Err(ErrorCode::InvalidArgument);
            }
            last = end;
            if start >= duration {
                continue;
            }
            let end_slot = (u128::from(end.min(duration)) * SLOTS as u128)
                .div_ceil(u128::from(duration)) as usize;
            let value = f32::from(range.intensity) / 100.;
            for sample in &mut native[slot(start, duration)..end_slot] {
                *sample = sample.max(value);
            }
        }
        let mut comments = [0_f32; SLOTS];
        let mut previous = None;
        for sample in activity {
            let start = sample.start_ms.0;
            if sample.count == 0
                || start >= MAX_MS
                || previous.is_some_and(|p| p >= start)
                || iris_api::validate_single_line(&sample.preview, 96).is_err()
            {
                return Err(ErrorCode::InvalidArgument);
            }
            previous = Some(start);
            if start < duration {
                comments[slot(start, duration)] +=
                    sample.count as f32 + (sample.likes as f32).ln_1p();
            }
        }
        let samples = if native.iter().any(|v| *v > 0.) {
            Self::smooth(native, false)
        } else if comments.iter().any(|v| *v > 0.) {
            Self::smooth(comments, true)
        } else {
            return Ok(None);
        };
        let slots = std::array::from_fn::<_, SLOTS, _>(|i| {
            let center = ((u128::from(duration) * (2 * i + 1) as u128 + SLOTS as u128)
                / (2 * SLOTS) as u128) as u64;
            (center.min(duration - 1), samples[i])
        });
        let peaks = peaks(&slots, duration, u64::MAX);
        Ok(Some(Self { samples, peaks }))
    }

    /// RMS observations are host-owned, from the selected audio track and
    /// observed player clock. No raw audio, title or filename is retained.
    pub fn audio(duration: u64, samples: &[(u64, f32)]) -> Result<Option<Self>, ErrorCode> {
        if duration == 0 {
            return Ok(None);
        }
        if samples.len() > SLOTS {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut levels = [0_f32; SLOTS];
        let mut observed = Vec::with_capacity(samples.len());
        for &(position, db) in samples {
            if !db.is_finite() || position >= duration {
                return Err(ErrorCode::RangeInvalid);
            }
            let value = ((db + 72.) / 72.).clamp(0., 1.);
            observed.push((position, value));
            let level = &mut levels[slot(position, duration)];
            *level = level.max(value);
        }
        if !levels.iter().any(|v| *v > 0.) {
            return Ok(None);
        }
        // A whole excerpt may fit inside one display slot. Its center can be
        // minutes outside the recording interval the user actually scanned.
        observed.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.total_cmp(&a.1)));
        observed.dedup_by_key(|p| p.0);
        Ok(Some(Self {
            samples: Self::smooth(levels, false),
            peaks: peaks(&observed, duration, MIN_SPACING_MS),
        }))
    }

    fn smooth(levels: [f32; SLOTS], normalize: bool) -> [f32; SLOTS] {
        let mut samples = std::array::from_fn::<_, SLOTS, _>(|center| {
            let (mut sum, mut total) = (0., 0.);
            for (i, w) in [1., 2., 3., 2., 1.].into_iter().enumerate() {
                if let Some(value) = (center + i)
                    .checked_sub(2)
                    .and_then(|index| levels.get(index))
                {
                    sum += *value * w;
                    total += w;
                }
            }
            sum / total
        });
        if normalize {
            let scale = samples.iter().copied().fold(0., f32::max);
            if scale > 0. {
                for sample in &mut samples {
                    *sample = (*sample / scale).sqrt();
                }
            }
        }
        samples
    }
}

fn peaks(points: &[(u64, f32)], duration: u64, max_gap: u64) -> Vec<u64> {
    // Widely spaced RMS probes are independent observations. Within a
    // continuous excerpt use its own floor, excluding unscanned regions.
    let gap = |i: usize| points[i].0 - points[i - 1].0 > max_gap;
    let low = if points.len() == 1 || (1..points.len()).any(gap) {
        0.
    } else {
        points.iter().map(|p| p.1).fold(f32::INFINITY, f32::min)
    };
    let high = points.iter().map(|p| p.1).fold(0., f32::max);
    if high - low < 0.02 {
        return Vec::new();
    }
    let mut candidates: Vec<_> = (0..points.len())
        .filter(|&i| {
            points[i].1 >= low + 0.45 * (high - low)
                && (i == 0 || gap(i) || points[i].1 > points[i - 1].1)
                && (i + 1 == points.len() || gap(i + 1) || points[i].1 >= points[i + 1].1)
        })
        .collect();
    candidates.sort_by(|&a, &b| points[b].1.total_cmp(&points[a].1));
    let mut times = Vec::<u64>::new();
    let distance = (duration / 8).clamp(MIN_SPACING_MS, 24_000);
    for i in candidates {
        let center = points[i].0;
        if times.iter().all(|t| t.abs_diff(center) >= distance) {
            times.push(center);
            if times.len() == 10 {
                break;
            }
        }
    }
    times.sort_unstable();
    times
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::v2::WireU64;

    fn sample(start: u64, likes: u32) -> ActivitySample {
        ActivitySample {
            start_ms: WireU64(start),
            count: 2,
            likes,
            preview: String::new(),
        }
    }

    #[test]
    fn prefer_real_heat_and_likes_break_a_tie_in_equal_density() {
        let activity = [sample(25_000, 0), sample(75_000, 10)];
        let curve = Curve::audience(100_000, &[], &activity).unwrap().unwrap();
        assert_eq!(curve.peaks, [25_195, 75_195]);
        assert!(curve.samples[192] > curve.samples[64]);
        let heat = [HeatRange {
            start_ms: WireU64(50_000),
            end_ms: WireU64(50_001),
            intensity: 100,
        }];
        let native = Curve::audience(100_000, &heat, &activity).unwrap().unwrap();
        assert_eq!(native.peaks, [50_195]);
        assert_eq!(native.samples[64], 0.);
    }

    #[test]
    fn no_duration_no_data_bad_samples_and_flat_lines_have_no_navigation() {
        assert!(Curve::audience(0, &[], &[sample(0, 1)]).unwrap().is_none());
        assert!(Curve::audio(1, &[(0, -72.)]).unwrap().is_none());
        assert!(Curve::audio(100, &[(0, f32::NAN)]).is_err());
        assert!(Curve::audience(90, &[], &[sample(2, 1), sample(2, 1)]).is_err());
        assert!(
            Curve::audience(90, &[], &[sample(100, 1)])
                .unwrap()
                .is_none()
        );
        let heat = [HeatRange {
            start_ms: WireU64(0),
            end_ms: WireU64(99),
            intensity: 50,
        }];
        assert!(
            Curve::audience(90, &heat, &[])
                .unwrap()
                .unwrap()
                .peaks
                .is_empty()
        );
    }

    #[test]
    fn one_short_excerpt_in_a_long_recording_uses_measured_times_not_display_bins() {
        let excerpt = [(5_500, -18.), (4_037, -6.), (4_037, -42.), (3_000, -70.)];
        let curve = Curve::audio(86_400_000, &excerpt).unwrap().unwrap();
        assert_eq!(curve.peaks, [4_037]);
        assert!(curve.samples[0] > 0.);
    }

    #[test]
    fn a_continuous_flat_excerpt_has_no_peak_at_the_boundary_of_unobserved_audio() {
        let excerpt: Vec<_> = (0..256).map(|i| (70_000 + i * 58, -12.)).collect();
        let curve = Curve::audio(7_200_000, &excerpt).unwrap().unwrap();
        assert!(curve.peaks.is_empty());
    }

    #[test]
    fn strongest_ten_first_then_sorted_by_verified_time() {
        let levels: Vec<_> = (0..20)
            .map(|i| (i * 50_000, if i == 0 { -24. } else { -6. }))
            .collect();
        let times = Curve::audio(1_000_000, &levels).unwrap().unwrap().peaks;
        assert_eq!(times.len(), 10);
        assert!(times.windows(2).all(|s| s[1] - s[0] >= 24_000));
    }
}
