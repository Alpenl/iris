//! Draw only a host-verified 256-point series. Neither the cursor nor the
//! count of played frames is a proxy for audience activity.
use std::rc::Rc;

/// Quiet baseline height and peak crest ceiling inside the 18px timeline hit band.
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

fn spline_at(curve: &[f32; 256], ratio: f32) -> f32 {
    let n = curve.len();
    let last = (n - 1) as f32;
    let x = (ratio.clamp(0., 1.) * last).clamp(0., last);
    let y = |idx: usize| curve[idx].clamp(0., 1.);
    if x < 1.5 {
        let t = (2. - (4. - 2. * x).max(0.).sqrt()).clamp(0., 1.);
        let omt = 1. - t;
        let end_y = 0.5 * (y(1) + y(2));
        return (omt * omt * y(0) + 2. * omt * t * y(1) + t * t * end_y).clamp(0., 1.);
    }
    if x >= last - 0.5 {
        let t = ((x - (last - 0.5)) * 2.).clamp(0., 1.);
        let start_y = 0.5 * (y(n - 2) + y(n - 1));
        return (start_y + (y(n - 1) - start_y) * t).clamp(0., 1.);
    }
    let i = ((x + 0.5).floor() as usize).clamp(2, n - 2);
    let t = (x - (i as f32 - 0.5)).clamp(0., 1.);
    let omt = 1. - t;
    (0.5 * omt * omt * y(i - 1) + (0.5 + t - t * t) * y(i) + 0.5 * t * t * y(i + 1)).clamp(0., 1.)
}

impl Curve {
    pub(super) fn checked(samples: &[f32; 256]) -> Option<Self> {
        if samples.iter().any(|v| !(0.0..=1.).contains(v)) || samples.iter().all(|v| *v == 0.) {
            return None;
        }
        let crests = std::array::from_fn(|i| {
            let amp = spline_at(samples, i as f32 / 255.).powf(0.8);
            CURVE_BASELINE_Y - (CURVE_FLOOR_H + (CURVE_MAX_H - CURVE_FLOOR_H) * amp)
        });
        Some(Self(Rc::new(CurveData {
            #[cfg(test)]
            samples: *samples,
            crests,
        })))
    }

    /// Evaluates the midpoint quadratic spline through the 256 validated samples
    /// at normalized coordinate `ratio ∈ [0, 1]`, matching main's smooth silhouette.
    #[cfg(test)]
    pub(super) fn spline(&self, ratio: f32) -> f32 {
        spline_at(&self.0.samples, ratio)
    }

    /// Precomputed crest Y coordinate for sample index `0..256`.
    #[inline]
    pub(super) fn crest_at(&self, index: usize) -> f32 {
        self.0.crests[index]
    }

    /// Crest Y coordinate inside the 18px rail canvas (`0..=18`), shared by both
    /// the filled silhouette and the circular curve playhead.
    pub(super) fn crest_y(&self, ratio: f32) -> f32 {
        let slot = ratio.clamp(0., 1.) * 255.;
        let lo = (slot as usize).min(255);
        let hi = (lo + 1).min(255);
        let frac = slot - lo as f32;
        let a = self.0.crests[lo];
        a + (self.0.crests[hi] - a) * frac
    }

    /// Offset from the track center in logical pixels. Both the path and
    /// the current position thumb use this interpolation, including at EOF.
    #[cfg(test)]
    pub(super) fn offset(&self, ratio: f32) -> f32 {
        let slot = ratio.clamp(0., 1.) * (self.0.samples.len() - 1) as f32;
        let left = slot.floor() as usize;
        let right = (left + 1).min(self.0.samples.len() - 1);
        let intensity = self.0.samples[left]
            + (self.0.samples[right] - self.0.samples[left]) * (slot - left as f32);
        (0.5 - intensity) * 8.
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
        assert_eq!(curve.offset(0.), 4.);
        assert_eq!(curve.offset(1.), -4.);
        assert!(curve.offset(254.5 / 255.).abs() < 0.001);
        for value in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            input[7] = value;
            assert!(Curve::checked(&input).is_none());
        }
    }

    #[test]
    fn midpoint_spline_stays_bounded_and_matches_flat_and_endpoint_crests() {
        let flat = [0.6; 256];
        let curve = Curve::checked(&flat).unwrap();
        for step in 0..=32 {
            let ratio = step as f32 / 32.;
            assert!((curve.spline(ratio) - 0.6).abs() < 1e-4);
            let y = curve.crest_y(ratio);
            assert!(
                (CURVE_BASELINE_Y - CURVE_MAX_H..=CURVE_BASELINE_Y - CURVE_FLOOR_H).contains(&y)
            );
        }

        let mut ramp = [0.; 256];
        for (i, slot) in ramp.iter_mut().enumerate() {
            *slot = i as f32 / 255.;
        }
        let ramp_curve = Curve::checked(&ramp).unwrap();
        assert!((ramp_curve.crest_y(0.) - (CURVE_BASELINE_Y - CURVE_FLOOR_H)).abs() < 1e-4);
        assert!((ramp_curve.crest_y(1.) - (CURVE_BASELINE_Y - CURVE_MAX_H)).abs() < 1e-4);
        assert!(ramp_curve.crest_y(0.5) < ramp_curve.crest_y(0.25));
    }
}
