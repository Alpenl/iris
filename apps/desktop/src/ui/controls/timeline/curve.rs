//! Draw only a host-verified 256-point series. Neither the cursor nor the
//! count of played frames is a proxy for audience activity.
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct Curve(Rc<[f32; 256]>);

impl Curve {
    pub(super) fn checked(samples: &[f32; 256]) -> Option<Self> {
        if samples.iter().any(|v| !(0.0..=1.).contains(v)) || samples.iter().all(|v| *v == 0.) {
            return None;
        }
        Some(Self(Rc::new(*samples)))
    }

    /// Offset from the track center in logical pixels. Both the path and
    /// the current position thumb use this interpolation, including at EOF.
    pub(super) fn offset(&self, ratio: f32) -> f32 {
        let slot = ratio.clamp(0., 1.) * (self.0.len() - 1) as f32;
        let left = slot.floor() as usize;
        let right = (left + 1).min(self.0.len() - 1);
        let intensity = self.0[left] + (self.0[right] - self.0[left]) * (slot - left as f32);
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
}
