//! Pan in photo coordinates and clamp each pane to its own bounds. Linked
//! panes share a focus, independent panes keep the other transform frozen.
use super::Album;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Pan([f32; 2]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Frame {
    pub(super) pan: Pan,
    pub(super) zoom: f32,
}

/// The album still owns the active zoom level and the rating candidate.
/// Only the inactive transform needs storing, never a second photo or album.
#[derive(Default)]
pub(super) struct Viewports {
    pub(super) pan: Pan,
    independent: Option<(Side, Frame)>,
}

impl Viewports {
    pub(super) fn active(&self) -> Option<Side> {
        self.independent.map(|(side, _)| side)
    }

    pub(super) fn frames(&self, album: &Album) -> [Frame; 2] {
        let active = Frame {
            pan: self.pan,
            zoom: album.zoom(),
        };
        match self.independent {
            None => [active; 2],
            Some((Side::Left, right)) => [active, right],
            Some((Side::Right, left)) => [left, active],
        }
    }

    pub(super) fn toggle_link(&mut self, album: &Album) {
        // Start on the candidate. Relink from the side being inspected.
        self.independent = match self.independent {
            None => Some((Side::Right, self.frames(album)[0])),
            Some(_) => None,
        };
    }

    pub(super) fn switch_side(&mut self, album: &mut Album) {
        let Some((side, other)) = &mut self.independent else {
            return;
        };
        *side = match side {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        std::mem::swap(&mut self.pan, &mut other.pan);
        let zoom = std::mem::replace(&mut other.zoom, album.zoom());
        self.restore_zoom(album, zoom);
    }

    pub(super) fn fit(&mut self, album: &mut Album) {
        self.restore_zoom(album, 1.);
    }

    // Saved zoom values come from this album. Walk its bounded scale
    // without duplicating the host's zoom levels or changing the candidate.
    fn restore_zoom(&mut self, album: &mut Album, zoom: f32) {
        let increase = album.zoom() < zoom;
        while album.zoom() != zoom {
            let before = album.zoom();
            album.magnify(increase);
            if album.zoom() == before {
                break;
            }
        }
        self.pan.constrain(album.zoom());
    }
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
    use super::{Album, Direction::*, Pan, Side, Viewports};
    use iris_app::resume::{ContentId, ContentRevision, MediaKey, ProfileId};
    use std::path::Path;

    fn photos() -> Album {
        let root = Path::new(if cfg!(windows) { "C:/album" } else { "/album" });
        let key = |id| MediaKey {
            profile: ProfileId(1),
            content: ContentId(id),
            revision: ContentRevision(1),
        };
        let rows = (1..=3).map(|id| (key(id), root.join(format!("{id}.jpg"))));
        Album::new(root, key(1), rows).unwrap()
    }

    #[test]
    fn zooming_the_right_photo_leaves_the_left_at_fit() {
        let pane = [200., 100.];
        let photo = [1200., 600.];
        let mut album = photos();
        let mut views = Viewports::default();
        assert_eq!(views.active(), None);
        let fit = views.frames(&album)[0];
        views.toggle_link(&album);
        assert_eq!(views.active(), Some(Side::Right));
        views.restore_zoom(&mut album, 2.);
        views.pan.step(Right, album.zoom());
        let [left, right] = views.frames(&album);
        assert_eq!(left, fit);
        assert_eq!(
            left.pan.layout(pane, photo, left.zoom).unwrap(),
            ([0., 0.], pane)
        );
        assert_eq!(
            right.pan.layout(pane, photo, right.zoom).unwrap(),
            ([-200., -50.], [400., 200.])
        );

        // Changing the target alone must not move either image.
        views.switch_side(&mut album);
        assert_eq!(views.active(), Some(Side::Left));
        assert_eq!(album.zoom(), 1.);
        assert_eq!(views.frames(&album), [left, right]);
        views.restore_zoom(&mut album, 4.);
        views.pan.step(Down, album.zoom());
        let enlarged = views.frames(&album)[0];
        assert_eq!(enlarged.pan.center(), [0.5, 0.625]);
        assert_eq!(views.frames(&album)[1], right);
        views.switch_side(&mut album);
        assert_eq!(album.zoom(), 2.);
        assert_eq!(views.frames(&album), [enlarged, right]);

        // Fit only the right. Re-link from the selected left including its pan.
        views.fit(&mut album);
        assert_eq!(views.frames(&album), [enlarged, fit]);
        views.switch_side(&mut album);
        views.toggle_link(&album);
        assert_eq!(views.active(), None);
        assert_eq!(views.frames(&album), [enlarged; 2]);
    }

    #[test]
    fn inspecting_the_left_never_retargets_a_rating_or_resets_the_right() {
        let mut album = photos();
        let pinned = album.left().media();
        let candidate = album.right();
        let mut views = Viewports::default();
        views.restore_zoom(&mut album, 3.);
        views.pan.step(Left, album.zoom());
        let before = views.frames(&album);
        assert_eq!(before[0], before[1]);
        views.toggle_link(&album);
        assert_eq!(views.frames(&album), before);
        views.restore_zoom(&mut album, 8.);
        views.pan.step(Down, album.zoom());
        views.switch_side(&mut album);
        let [left, right] = views.frames(&album);
        assert_eq!(left, before[0]);
        assert_eq!(views.active(), Some(Side::Left));
        assert_eq!(album.saved(&candidate, pinned), None);
        assert_eq!(album.saved(&candidate, candidate.media()), Some(true));
        assert_eq!(album.saved(&candidate, candidate.media()), None);
        assert_eq!(album.left().media(), pinned);
        assert_eq!(album.right().media().content, ContentId(3));
        assert_eq!(views.frames(&album), [left, right]);
        for photo in [[800., 480.], [480., 800.]] {
            let (at, size) = right.pan.layout([96., 72.], photo, right.zoom).unwrap();
            for (axis, middle) in [48., 36.].into_iter().enumerate() {
                let center = (middle - at[axis]) / size[axis];
                assert!((center - right.pan.center()[axis]).abs() < 0.0001);
            }
        }
        assert!(album.step(false));
        assert!(!album.current(&candidate));
        views.switch_side(&mut album);
        views.toggle_link(&album);
        assert_eq!(views.frames(&album), [right; 2]);
        views.switch_side(&mut album);
        assert_eq!(views.active(), None);
        views.toggle_link(&album);
        assert_eq!(views.frames(&album), [right; 2]);
    }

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
