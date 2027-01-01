//! Draw only a host-verified 256-point series. Neither the cursor nor the
//! count of played frames is a proxy for audience activity.
use std::rc::Rc;

const CURVE_FLOOR_H: f32 = 2.;
const CURVE_MAX_H: f32 = 12.;
pub(super) const CURVE_BASELINE_Y: f32 = 14.;

struct CurveData {
    #[cfg(test)]
    samples: [f32; 256],
    crests: [f32; 256],
}

#[derive(Clone)]
pub(super) struct Curve(Rc<CurveData>);

#[inline]
fn clean_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(0., 1.)
    } else {
        0.
    }
}

/// Downsamples an arbitrary-length validated highlight energy series (`0.0..=1.0`)
/// into the canonical 256-point timeline curve in a single contiguous O(N) pass.
pub(super) fn downsample_series(points: &[f32]) -> Option<[f32; 256]> {
    let len = points.len();
    if len == 0 {
        return None;
    }
    if let Ok(exact) = <&[f32; 256]>::try_from(points) {
        return (exact.iter().all(|v| (0.0..=1.).contains(v)) && exact.iter().any(|&v| v > 0.))
            .then_some(*exact);
    }
    let (mut out, mut any_nonzero) = ([0.0_f32; 256], false);
    if len > 256 {
        for (bucket, dst) in out.iter_mut().enumerate() {
            let start = bucket * len / 256;
            let slice = &points[start..((bucket + 1) * len / 256).max(start + 1).min(len)];
            let (mut peak, mut sum) = (0.0_f32, 0.0_f32);
            for &v in slice {
                if !(0.0..=1.).contains(&v) {
                    return None;
                }
                peak = peak.max(v);
                sum += v;
            }
            let blended = (0.65 * peak + 0.35 * (sum / slice.len() as f32)).clamp(0., 1.);
            any_nonzero |= blended > 0.;
            *dst = blended;
        }
        return any_nonzero.then_some(out);
    }
    if !points.iter().all(|v| (0.0..=1.).contains(v)) || !points.iter().any(|&v| v > 0.) {
        return None;
    }
    let last = (len - 1) as f32;
    for (bucket, dst) in out.iter_mut().enumerate() {
        let pos = if len == 1 {
            0.
        } else {
            (bucket as f32 / 255.) * last
        };
        let lo = (pos as usize).min(len - 1);
        let hi = (lo + 1).min(len - 1);
        *dst = (points[lo] + (points[hi] - points[lo]) * (pos - lo as f32)).clamp(0., 1.);
    }
    Some(out)
}

fn spline_at(curve: &[f32; 256], ratio: f32) -> f32 {
    let last = 255.0_f32;
    let x = (clean_ratio(ratio) * last).clamp(0., last);
    let y = |idx: usize| curve[idx].clamp(0., 1.);
    if x < 1.5 {
        let t = (2. - (4. - 2. * x).max(0.).sqrt()).clamp(0., 1.);
        let omt = 1. - t;
        return (omt * omt * y(0) + 2. * omt * t * y(1) + t * t * 0.5 * (y(1) + y(2)))
            .clamp(0., 1.);
    }
    if x >= last - 0.5 {
        let t = ((x - (last - 0.5)) * 2.).clamp(0., 1.);
        let start_y = 0.5 * (y(254) + y(255));
        return (start_y + (y(255) - start_y) * t).clamp(0., 1.);
    }
    let i = ((x + 0.5).floor() as usize).clamp(2, 254);
    let t = (x - (i as f32 - 0.5)).clamp(0., 1.);
    let omt = 1. - t;
    (0.5 * omt * omt * y(i - 1) + (0.5 + t - t * t) * y(i) + 0.5 * t * t * y(i + 1)).clamp(0., 1.)
}

impl Curve {
    pub(super) fn checked(points: &[f32]) -> Option<Self> {
        let samples = downsample_series(points)?;
        let crests = std::array::from_fn(|i| {
            let amp = spline_at(&samples, i as f32 / 255.).powf(0.8);
            CURVE_BASELINE_Y - (CURVE_FLOOR_H + (CURVE_MAX_H - CURVE_FLOOR_H) * amp)
        });
        Some(Self(Rc::new(CurveData {
            #[cfg(test)]
            samples,
            crests,
        })))
    }

    #[cfg(test)]
    pub(super) fn spline(&self, ratio: f32) -> f32 {
        spline_at(&self.0.samples, ratio)
    }

    #[inline]
    pub(super) fn crest_at(&self, index: usize) -> f32 {
        self.0.crests[index]
    }

    pub(super) fn crest_y(&self, ratio: f32) -> f32 {
        let slot = clean_ratio(ratio) * 255.;
        let lo = (slot as usize).min(255);
        let a = self.0.crests[lo];
        a + (self.0.crests[(lo + 1).min(255)] - a) * (slot - lo as f32)
    }

    #[cfg(test)]
    pub(super) fn offset(&self, ratio: f32) -> f32 {
        let slot = clean_ratio(ratio) * 255.;
        let lo = (slot.floor() as usize).min(255);
        let a = self.0.samples[lo];
        (0.5 - (a + (self.0.samples[(lo + 1).min(255)] - a) * (slot - lo as f32))) * 8.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_invalid_or_empty_analyses_leave_the_standard_track_intact() {
        let mut input = [0.; 256];
        assert!(Curve::checked(&input).is_none());
        input[255] = 1.;
        let curve = Curve::checked(&input).unwrap();
        assert_eq!((curve.offset(0.), curve.offset(1.)), (4., -4.));
        assert!(curve.offset(254.5 / 255.).abs() < 0.001);
        for value in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            input[7] = value;
            assert!(Curve::checked(&input).is_none());
        }
    }

    #[test]
    fn midpoint_spline_stays_bounded_and_matches_flat_and_endpoint_crests() {
        let curve = Curve::checked(&[0.6; 256]).unwrap();
        for step in 0..=32 {
            let ratio = step as f32 / 32.;
            assert!((curve.spline(ratio) - 0.6).abs() < 1e-4);
            let y = curve.crest_y(ratio);
            assert!(
                (CURVE_BASELINE_Y - CURVE_MAX_H..=CURVE_BASELINE_Y - CURVE_FLOOR_H).contains(&y)
            );
        }
        let ramp: [f32; 256] = std::array::from_fn(|i| i as f32 / 255.);
        let rc = Curve::checked(&ramp).unwrap();
        assert!((rc.crest_y(0.) - (CURVE_BASELINE_Y - CURVE_FLOOR_H)).abs() < 1e-4);
        assert!((rc.crest_y(1.) - (CURVE_BASELINE_Y - CURVE_MAX_H)).abs() < 1e-4);
        assert!(rc.crest_y(0.5) < rc.crest_y(0.25));
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(
                rc.crest_y(v).is_finite() && rc.spline(v).is_finite() && rc.offset(v).is_finite()
            );
        }
    }

    #[test]
    fn downsample_series_preserves_peaks_and_rejects_invalid_samples() {
        assert!(downsample_series(&[]).is_none() && downsample_series(&[0.0; 1024]).is_none());
        let mut raw = vec![0.1_f32; 100_000];
        raw[50_000] = 1.0;
        let buckets = downsample_series(&raw).unwrap();
        assert!((buckets[128] - 0.685).abs() < 0.01 && Curve::checked(&buckets).is_some());
        raw[77_777] = f32::NAN;
        assert!(downsample_series(&raw).is_none());
    }
}
