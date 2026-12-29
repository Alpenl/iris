//! Inspect the same point in each photo. Pan in photo coordinates, then
//! clamp each pane independently so a portrait beside a landscape stays visible.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Pan([f32; 2]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Pan {
    pub(super) fn step(&mut self, direction: Direction, zoom: f32) {
        let delta = 0.5 / zoom;
        match direction {
            Direction::Left => self.0[0] -= delta,
            Direction::Right => self.0[0] += delta,
            Direction::Up => self.0[1] -= delta,
            Direction::Down => self.0[1] += delta,
        }
        self.constrain(zoom);
    }

    pub(super) fn constrain(&mut self, zoom: f32) {
        let limit = 0.5 - 0.5 / zoom;
        self.0 = self.0.map(|axis| axis.clamp(-limit, limit));
    }

    pub(super) fn center(self) -> [f32; 2] {
        self.0.map(|axis| axis + 0.5)
    }

    pub(super) fn layout(
        self,
        pane: [f32; 2],
        pixels: [f32; 2],
        zoom: f32,
    ) -> Option<([f32; 2], [f32; 2])> {
        if !pane
            .into_iter()
            .chain(pixels)
            .all(|n| n.is_finite() && n > 0.)
        {
            return None;
        }
        let scale = (pane[0] / pixels[0]).min(pane[1] / pixels[1]) * zoom;
        let size = pixels.map(|axis| axis * scale);
        let offset = std::array::from_fn(|axis| {
            let gap = pane[axis] - size[axis];
            if gap >= 0. {
                gap / 2.
            } else {
                (gap / 2. - self.0[axis] * size[axis]).clamp(gap, 0.)
            }
        });
        Some((offset, size))
    }
}

#[cfg(test)]
mod tests {
    use super::{Direction::*, Pan};

    #[test]
    fn one_focus_survives_a_new_photo_and_a_small_resized_pane() {
        let mut pan = Pan::default();
        pan.step(Right, 4.);
        pan.step(Up, 4.);
        assert_eq!(pan.center(), [0.625, 0.375]);
        for (pane, photo) in [
            ([300., 200.], [1200., 900.]),
            ([300., 200.], [900., 1200.]),
            ([98., 72.], [720., 480.]),
        ] {
            let (at, size) = pan.layout(pane, photo, 4.).unwrap();
            for i in 0..2 {
                let visible_center = (pane[i] / 2. - at[i]) / size[i];
                assert!((visible_center - pan.center()[i]).abs() < 0.0001);
            }
        }
    }

    #[test]
    fn panning_at_either_limit_never_loses_a_narrow_photo() {
        let mut pan = Pan::default();
        for _ in 0..30 {
            pan.step(Right, 8.);
            pan.step(Down, 8.);
        }
        let pane = [160., 96.];
        assert_eq!(
            pan.layout(pane, [16., 1.], 8.),
            Some(([-1120., 8.], [1280., 80.]))
        );
        assert_eq!(
            pan.layout(pane, [1., 16.], 8.),
            Some(([56., -672.], [48., 768.]))
        );
        for _ in 0..30 {
            pan.step(Left, 8.);
            pan.step(Up, 8.);
        }
        assert_eq!(pan.layout(pane, [16., 1.], 8.).unwrap().0, [0., 8.]);
        assert_eq!(pan.layout(pane, [1., 16.], 8.).unwrap().0, [56., 0.]);
        pan.constrain(2.);
        assert_eq!(pan.center(), [0.25, 0.25]);
        pan.constrain(1.);
        assert_eq!(pan.center(), [0.5, 0.5]);
        assert_eq!(
            pan.layout(pane, [16., 1.], 1.),
            Some(([0., 43.], [160., 10.]))
        );
    }

    #[test]
    fn no_paint_when_minimized_or_missing_pixels() {
        let pan = Pan::default();
        assert!(pan.layout([0., 90.], [1., 1.], 8.).is_none());
        assert!(pan.layout([48., 90.], [1., f32::NAN], 1.).is_none());
    }
}
