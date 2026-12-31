//! A window measures logical pixels. Photo dimensions and the 1:1 command
//! refer to the oriented source and physical display pixels, respectively.

/// A point nearer to the edge than this counts as out of view.
const SHOW_EDGE: f64 = 40.;

#[derive(Clone, Copy)]
pub struct Geometry {
    pub size: [f64; 2],
    origin: [f64; 2],
    source: [f64; 2],
    backing: f64,
}

impl Geometry {
    pub fn new(
        [width, height]: [f64; 2],
        source: [u32; 2],
        backing: f64,
        [title, inputs, toolbar]: [f64; 3],
        [left, right]: [f64; 2],
    ) -> Option<Self> {
        let top = title + inputs;
        let size = [width - left - right, height - top - toolbar];
        if source.contains(&0)
            || [title, inputs, toolbar, left, right]
                .into_iter()
                .any(|v| v < 0.)
            || ![size[0], size[1], backing]
                .into_iter()
                .all(|n| n.is_finite() && n > 0.)
        {
            return None;
        }
        Some(Self {
            size,
            origin: [left, top],
            source: source.map(f64::from),
            backing,
        })
    }

    pub fn anchor(self, [x, y]: [f64; 2]) -> Option<[f64; 2]> {
        let x = x - self.origin[0];
        let y = y - self.origin[1];
        ((0.0..self.size[0]).contains(&x) && (0.0..self.size[1]).contains(&y)).then_some([x, y])
    }

    fn fit(self) -> f64 {
        (self.size[0] / self.source[0]).min(self.size[1] / self.source[1]) * self.backing
    }

    // Four stops below fit through six above it, extended to reach actual
    // pixels even for a tiny icon or a very large original.
    fn limits(self) -> [f64; 2] {
        let fit = self.fit();
        [(fit / 16.).min(1.), (fit * 64.).max(1.)]
    }

    fn scaled(self, ratio: f64) -> [f64; 2] {
        self.source.map(|v| v * (ratio / self.backing))
    }

    // A fraction of the displayed image identifies the same source position
    // across resizes. Clamp before saving so a reverse drag works immediately.
    fn at(self, ratio: f64, origin: [f64; 2]) -> Mode {
        let size = self.scaled(ratio);
        let pan = std::array::from_fn(|axis| {
            let gap = self.size[axis] - size[axis];
            if gap >= 0. {
                0.
            } else {
                (origin[axis].clamp(gap, 0.) - gap * 0.5) / size[axis]
            }
        });
        Mode::Scale { ratio, pan }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Mode {
    #[default]
    Fit,
    // Retain reading progress through resizes, including a temporarily
    // non-scrollable viewport.
    Width(f64),
    Scale {
        ratio: f64,
        pan: [f64; 2],
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct View {
    mode: Mode,
    before_peek: Option<Mode>,
    keep: bool,
}

pub struct Layout {
    pub origin: [f64; 2],
    pub size: [f64; 2],
    pub ratio: f64,
}

impl Layout {
    fn at_actual_size(&self) -> bool {
        (self.ratio - 1.).abs() <= 1e-9
    }

    pub fn zoom_label(&self) -> String {
        let percent = self.ratio * 100.;
        if percent < 1. {
            "<1%".to_owned()
        } else if percent.round() == 100. && !self.at_actual_size() {
            "≈100%".to_owned()
        } else {
            format!("{percent:.0}%")
        }
    }
}

#[derive(Clone, Copy)]
pub enum Change {
    Fit,
    Width,
    Actual(Option<[f64; 2]>),
    Zoom(f64, Option<[f64; 2]>),
    ZoomTo(f64),
    Pan([f64; 2]),
    /// Bring a point, in fractions of the shown picture, into view.
    Show([f64; 2]),
    Peek(Option<[f64; 2]>),
    Keep,
}

impl Change {
    pub fn shortcut(
        key: &str,
        alt: bool,
        shift: bool,
        held: bool,
        anchor: Option<[f64; 2]>,
    ) -> Option<Self> {
        use Change::*;
        match (key, alt, shift) {
            ("i", true, false) if !held => Some(Actual(None)),
            ("0", false, false) => Some(Fit),
            ("=", false, _) | ("+", false, _) => Some(Zoom(0.25, None)),
            ("-", false, false) => Some(Zoom(-0.25, None)),
            ("k", false, false) if !held => Some(Keep),
            ("z", false, false) if !held => Some(Peek(anchor)),
            ("up" | "down", false, _) => {
                let delta = if key == "up" { 64. } else { -64. };
                Some(Pan(if shift { [delta, 0.] } else { [0., delta] }))
            }
            _ => None,
        }
    }
}

impl View {
    pub fn layout(self, g: Geometry) -> Layout {
        let ratio = match self.mode {
            Mode::Fit => g.fit(),
            Mode::Width(_) => g.size[0] / g.source[0] * g.backing,
            Mode::Scale { ratio, .. } => {
                let [min, max] = g.limits();
                ratio.clamp(min, max)
            }
        };
        let size = g.scaled(ratio);
        let origin = std::array::from_fn(|axis| {
            let gap = g.size[axis] - size[axis];
            match self.mode {
                Mode::Width(progress) if axis == 1 && gap < 0. => gap * progress,
                Mode::Scale { pan, .. } if gap < 0. => {
                    (gap * 0.5 + pan[axis] * size[axis]).clamp(gap, 0.)
                }
                _ => gap * 0.5,
            }
        });
        Layout {
            origin,
            size,
            ratio,
        }
    }

    pub fn fits(self) -> bool {
        self.mode == Mode::Fit
    }

    pub fn fits_width(self) -> bool {
        matches!(self.mode, Mode::Width(_))
    }

    pub fn actual(self, g: Geometry) -> bool {
        matches!(self.mode, Mode::Scale { .. }) && self.layout(g).at_actual_size()
    }

    pub fn can_zoom(self, g: Geometry, increase: bool) -> bool {
        let [min, max] = g.limits();
        let current = self.layout(g).ratio;
        if increase {
            current < max
        } else {
            current > min
        }
    }

    pub fn keeping(self) -> bool {
        self.keep
    }

    pub fn release(&mut self) {
        if let Some(previous) = self.before_peek.take() {
            self.mode = previous;
        }
    }

    pub fn prepare(&mut self, same_album: bool, default_actual: bool) {
        self.release();
        if !same_album || !self.keep {
            self.mode = if default_actual {
                Mode::Scale {
                    ratio: 1.,
                    pan: [0., 0.],
                }
            } else {
                Mode::Fit
            };
        }
    }

    pub fn wheel(self, vertical: f64, precise: bool, modified: bool, anchor: [f64; 2]) -> Change {
        if self.fits_width() && !modified {
            Change::Pan([0., vertical])
        } else {
            let sensitivity = if precise { 0.45 } else { 1. };
            Change::Zoom(vertical / 240. * sensitivity, Some(anchor))
        }
    }

    fn anchored(self, g: Geometry, ratio: f64, anchor: [f64; 2]) -> Mode {
        let old = self.layout(g);
        let origin = std::array::from_fn(|axis| {
            anchor[axis] - (anchor[axis] - old.origin[axis]) * (ratio / old.ratio)
        });
        g.at(ratio, origin)
    }

    fn pan(&mut self, delta: [f64; 2], g: Geometry) {
        let old = self.layout(g);
        match self.mode {
            Mode::Fit => {}
            Mode::Width(progress) => {
                let span = old.size[1] - g.size[1];
                if span > 0. {
                    self.mode = Mode::Width((progress - delta[1] / span).clamp(0., 1.));
                }
            }
            Mode::Scale { .. } => {
                self.mode = g.at(old.ratio, std::array::from_fn(|i| old.origin[i] + delta[i]));
            }
        }
    }

    pub fn change(&mut self, change: Change, g: Geometry) {
        use Change::*;
        let mode = match change {
            Keep => {
                self.keep = !self.keep;
                return;
            }
            Actual(Some(p)) | Zoom(_, Some(p)) | Peek(Some(p)) | Pan(p)
                if !p.into_iter().all(f64::is_finite) =>
            {
                return;
            }
            Peek(anchor) => {
                if self.before_peek.is_none() {
                    let previous = self.mode;
                    self.change(if self.fits() { Actual(anchor) } else { Fit }, g);
                    self.before_peek = Some(previous);
                }
                return;
            }
            Pan(delta) => return self.pan(delta, g),
            Show(point) => {
                let layout = self.layout(g);
                let delta = std::array::from_fn(|axis| {
                    let at = layout.origin[axis] + layout.size[axis] * point[axis];
                    let edge = SHOW_EDGE.min(g.size[axis] * 0.25);
                    if (edge..=g.size[axis] - edge).contains(&at) {
                        0.
                    } else {
                        g.size[axis] * 0.5 - at
                    }
                });
                return self.pan(delta, g);
            }
            Fit => Mode::Fit,
            Width => Mode::Width(0.),
            Actual(_) if self.actual(g) => Mode::Fit,
            Actual(None) => Mode::Scale {
                ratio: 1.,
                pan: [0.; 2],
            },
            Actual(Some(p)) => self.anchored(g, 1., p),
            Zoom(stops, anchor) => {
                if !stops.is_finite() || stops == 0. || !self.can_zoom(g, stops > 0.) {
                    return;
                }
                let [min, max] = g.limits();
                // Successive quarter stops can finish a few ulps short of
                // a bound. Snap the ratio as well as the button state.
                let target = self.layout(g).ratio * stops.exp2();
                let ratio = if target <= min * (1. + 1e-9) {
                    min
                } else if target >= max * (1. - 1e-9) {
                    max
                } else {
                    target
                };
                if (ratio / g.fit() - 1.).abs() <= 1e-9 {
                    Mode::Fit
                } else {
                    self.anchored(g, ratio, anchor.unwrap_or_else(|| g.size.map(|n| n * 0.5)))
                }
            }
            ZoomTo(target) => {
                if !target.is_finite() || target <= 0. {
                    return;
                }
                let [min, max] = g.limits();
                let ratio = target.clamp(min, max);
                if (ratio / g.fit() - 1.).abs() <= 1e-9 {
                    Mode::Fit
                } else {
                    self.anchored(g, ratio, g.size.map(|n| n * 0.5))
                }
            }
        };
        // Explicit changes supersede the temporary view, even if Z is held.
        self.mode = mode;
        self.before_peek = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, Change::*, Geometry, View};

    fn geometry(size: [f64; 2], source: [u32; 2], scale: f64) -> Geometry {
        Geometry::new(size, source, scale, [0.; 3], [0.; 2]).unwrap()
    }

    #[test]
    fn showing_a_point_moves_only_a_picture_that_hides_it() {
        let g = geometry([800., 600.], [3200, 2400], 1.);
        let mut view = View::default();
        view.change(Show([0.9, 0.1]), g);
        assert!(view.fits());

        view.change(Actual(None), g);
        view.change(Show([0.5, 0.5]), g);
        assert_eq!(view.layout(g).origin, [-1200., -900.]);
        view.change(Show([0.25, 0.5]), g);
        assert_eq!(view.layout(g).origin, [-400., -900.]);
        // A corner cannot be centred. The picture stops at its own edge.
        view.change(Show([1., 0.]), g);
        assert_eq!(view.layout(g).origin, [-2400., 0.]);
    }

    #[test]
    fn input_bar_moves_the_anchor_and_reduces_the_visible_height_together() {
        let frame =
            |bar| Geometry::new([800., 702.], [3200, 2400], 1., [36., bar, 36.], [0.; 2]).unwrap();
        let plain = frame(0.);
        let mixed = frame(30.);
        assert_eq!(plain.size, [800., 630.]);
        assert_eq!(mixed.size, [800., 600.]);
        assert_eq!(plain.anchor([200., 516.]), Some([200., 480.]));
        assert_eq!(mixed.anchor([200., 516.]), Some([200., 450.]));
        assert_eq!(mixed.anchor([0., 66.]), Some([0., 0.]));
        for excluded in [[0., 65.], [200., 666.], [800., 70.], [0., f64::NAN]] {
            assert_eq!(mixed.anchor(excluded), None);
        }
        let mut view = View::default();
        assert_eq!(view.layout(plain).origin, [0., 15.]);
        assert_eq!(view.layout(mixed).origin, [0., 0.]);
        view.change(Actual(mixed.anchor([200., 516.])), mixed);
        assert_eq!(view.layout(mixed).origin, [-600., -1350.]);
        view.change(Pan([0., -2000.]), mixed);
        assert_eq!(view.layout(mixed).origin, [-600., -1800.]);
        assert_eq!(view.layout(plain).origin, [-600., -1770.]);
    }

    #[test]
    fn gallery_docks_share_one_local_stage_and_the_overlay_takes_no_layout_width() {
        let stage = |sides| Geometry::new([1100., 702.], [3200, 2400], 1., [36., 30., 36.], sides);
        let left = stage([300., 0.]).unwrap();
        let right = stage([0., 300.]).unwrap();
        let overlay = stage([0., 0.]).unwrap();
        assert_eq!(left.size, [800., 600.]);
        assert_eq!(left.size, right.size);
        assert_eq!(left.anchor([500., 516.]), Some([200., 450.]));
        assert_eq!(right.anchor([200., 516.]), left.anchor([500., 516.]));
        assert_eq!(left.anchor([299., 66.]), None);
        assert_eq!(left.anchor([300., 66.]), Some([0., 0.]));
        assert_eq!(right.anchor([800., 66.]), None);
        assert_eq!(overlay.anchor([900., 66.]), Some([900., 0.]));
        let mut view = View::default();
        assert_eq!(view.layout(overlay).origin, [150., 0.]);
        view.change(Actual(left.anchor([500., 516.])), left);
        assert_eq!(view.layout(left).origin, [-600., -1350.]);
        assert_eq!(view.layout(right).origin, view.layout(left).origin);
        for bad in [[-1., 0.], [0., f64::NAN], [1100., 0.], [400., 701.]] {
            assert!(stage(bad).is_none());
        }
    }

    #[test]
    fn actual_size_uses_device_pixels_and_toggles_back_to_fit() {
        let retina = geometry([800., 600.], [2400, 1200], 2.);
        let mut view = View::default();
        assert_eq!(view.layout(retina).size, [800., 400.]);
        assert_eq!(view.layout(retina).origin, [0., 100.]);
        view.change(Actual(None), retina);
        assert_eq!(view.layout(retina).size, [1200., 600.]);
        assert_eq!(view.layout(retina).origin, [-200., 0.]);
        let moved = geometry([800., 600.], [2400, 1200], 1.);
        assert_eq!(view.layout(moved).size, [2400., 1200.]);
        view.change(Actual(None), moved);
        assert_eq!(view, View::default());
    }

    #[test]
    fn zoom_readout_distinguishes_a_near_fit_from_device_pixels() {
        let mut view = View::default();
        let near = geometry([999., 600.], [1000, 500], 1.);
        assert_eq!(view.layout(near).zoom_label(), "≈100%");
        assert!(!view.actual(near));
        view.change(Actual(None), near);
        assert_eq!(view.layout(near).zoom_label(), "100%");
        assert!(view.actual(near));
        view.change(Fit, near);
        let strip = geometry([640., 60.], [320, 8192], 1.);
        assert_eq!(view.layout(strip).zoom_label(), "<1%");
        view.change(Width, strip);
        assert_eq!(view.layout(strip).zoom_label(), "200%");
    }

    #[test]
    fn actual_is_sticky_even_when_it_coincides_with_fit() {
        let mut view = View::default();
        let exact = geometry([800., 600.], [1600, 1200], 2.);
        view.change(Actual(None), exact);
        let larger = geometry([1000., 700.], [1600, 1200], 2.);
        assert_eq!(view.layout(larger).size, [800., 600.]);
        view.change(Fit, larger);
        assert_eq!(view.layout(larger).size[1], 700.);
    }

    #[test]
    fn width_starts_at_top_preserves_progress_and_centers_short_images() {
        let strip = geometry([500., 400.], [1000, 4000], 2.);
        let mut view = View::default();
        view.change(Width, strip);
        assert_eq!(view.layout(strip).origin, [0., 0.]);
        assert_eq!(view.layout(strip).size, [500., 2000.]);
        view.change(Pan([60., -400.]), strip);
        assert_eq!(view.layout(strip).origin, [0., -400.]);
        let wide = geometry([500., 400.], [4000, 1000], 1.);
        assert_eq!(view.layout(wide).origin, [0., 137.5]);
        let resized = geometry([600., 400.], [1000, 4000], 1.);
        assert_eq!(view.layout(resized).origin, [0., -500.]);
        view.change(Pan([0., -5000.]), resized);
        assert_eq!(view.layout(resized).origin, [0., -2000.]);
    }

    #[test]
    fn double_click_and_wheel_anchor_the_cursor_and_pan_stops_at_edges() {
        let screen = geometry([800., 600.], [3200, 2400], 1.);
        let pointer = Some([200., 450.]);
        let mut view = View::default();
        view.change(Actual(pointer), screen);
        assert_eq!(view.layout(screen).origin, [-600., -1350.]);
        view.change(Zoom(1., pointer), screen);
        assert_eq!(view.layout(screen).origin, [-1400., -3150.]);
        view.change(Pan([1e6, -1e6]), screen);
        assert_eq!(view.layout(screen).origin, [0., -4200.]);
        view.change(Fit, screen);
        view.change(Pan([50., 50.]), screen);
        assert_eq!(view.layout(screen).origin, [0., 0.]);
    }

    #[test]
    fn zoom_bounds_extend_to_one_to_one_for_tiny_icons_and_large_photos() {
        let mut view = View::default();
        let tiny = geometry([800., 600.], [8, 6], 2.);
        view.change(Zoom(-64., None), tiny);
        assert_eq!(view.layout(tiny).ratio, 1.);
        let big = geometry([100., 50.], [8192, 8192], 1.);
        view.change(Fit, big);
        view.change(Zoom(64., None), big);
        assert_eq!(view.layout(big).ratio, 1.);
        let normal = geometry([800., 600.], [1600, 1200], 1.);
        view.change(Zoom(64., None), normal);
        assert_eq!(view.layout(normal).ratio, 32.);
        view.change(Zoom(-64., None), normal);
        assert_eq!(view.layout(normal).ratio, 1. / 32.);
    }

    #[test]
    fn quarter_stops_reach_both_edges_without_an_extra_click() {
        let screen = geometry([800., 600.], [1600, 1200], 1.);
        for (step, clicks, ratio) in [(0.25, 24, 32.), (-0.25, 16, 1. / 32.)] {
            let mut view = View::default();
            for _ in 0..clicks {
                assert!(view.can_zoom(screen, step > 0.));
                view.change(Zoom(step, None), screen);
            }
            assert!(!view.can_zoom(screen, step > 0.));
            let at_edge = view;
            view.change(Zoom(step, None), screen);
            assert_eq!(view, at_edge);
            assert_eq!(view.layout(screen).ratio, ratio);
            view.change(Zoom(-step, None), screen);
            assert!((view.layout(screen).ratio / ratio - (-step).exp2()).abs() < 1e-9);
        }
    }

    #[test]
    fn peek_is_temporary_but_explicit_zoom_wins_over_key_release() {
        let screen = geometry([800., 600.], [3200, 2400], 1.);
        let mut view = View::default();
        view.change(Peek(None), screen);
        view.change(Pan([50., 30.]), screen);
        assert_eq!(view.layout(screen).origin, [-1150., -870.]);
        view.release();
        assert_eq!(view, View::default());
        view.change(Actual(None), screen);
        view.change(Peek(None), screen);
        assert_eq!(view.layout(screen).size, [800., 600.]);
        view.change(Zoom(1., None), screen);
        view.release();
        assert_eq!(view.layout(screen).size, [1600., 1200.]);
    }

    #[test]
    fn retained_view_preserves_source_center_and_clamps_to_the_next_photo() {
        let screen = geometry([800., 600.], [3200, 2400], 1.);
        let mut view = View::default();
        view.change(Actual(None), screen);
        view.change(Pan([320., -240.]), screen);
        view.change(Keep, screen);
        view.change(Peek(None), screen);
        view.prepare(true, false);
        view.prepare(true, false); // A failed intermediate decode has no geometry.
        let next = geometry([800., 600.], [1600, 1200], 1.);
        assert_eq!(view.layout(next).origin, [-240., -420.]);
        let small = geometry([800., 600.], [400, 300], 1.);
        assert_eq!(view.layout(small).origin, [200., 150.]);
        view.prepare(false, false);
        assert!(view.fits() && view.keeping());
        view.change(Keep, screen);
        view.change(Width, screen);
        view.prepare(true, false);
        assert_eq!(view, View::default());
    }

    #[test]
    fn wheel_reads_a_strip_until_explicit_zoom_is_requested() {
        let screen = geometry([800., 600.], [800, 2400], 1.);
        let mut view = View::default();
        view.change(Width, screen);
        let anchor = [100., 200.];
        view.change(view.wheel(-60., false, false, anchor), screen);
        assert!(view.fits_width());
        assert_eq!(view.layout(screen).origin, [0., -60.]);
        view.change(view.wheel(60., false, true, anchor), screen);
        assert!(!view.fits_width());
        let layout = view.layout(screen);
        assert_eq!(layout.ratio, 0.25f64.exp2());
        assert!(((200. - layout.origin[1]) / layout.ratio - 260.).abs() < 1e-9);
    }

    #[test]
    fn shortcut_scope_reserves_navigation_and_ratings_and_ignores_repeated_toggles() {
        for key in ["left", "right", "space", "1", "a", "g", "tab", "escape"] {
            assert!(Change::shortcut(key, false, false, false, None).is_none());
        }
        for (key, alt) in [("i", true), ("k", false), ("z", false)] {
            assert!(Change::shortcut(key, alt, false, false, None).is_some());
            assert!(Change::shortcut(key, alt, false, true, None).is_none());
            assert!(Change::shortcut(key, alt, true, false, None).is_none());
        }
        assert!(matches!(
            Change::shortcut("down", false, true, true, None),
            Some(Pan([-64., 0.]))
        ));
        assert!(matches!(
            Change::shortcut("=", false, false, true, None),
            Some(Zoom(0.25, None))
        ));
    }

    #[test]
    fn invalid_geometry_or_events_never_poison_later_input() {
        for bad in [0., -1., f64::NAN, f64::INFINITY] {
            assert!(Geometry::new([bad, 600.], [800, 600], 1., [0.; 3], [0.; 2]).is_none());
            assert!(Geometry::new([800., 600.], [800, 600], bad, [0.; 3], [0.; 2]).is_none());
        }
        assert!(Geometry::new([800., 600.], [800, 0], 1., [0.; 3], [0.; 2]).is_none());
        assert!(Geometry::new([800., 102.], [800, 600], 1., [36., 30., 36.], [0.; 2]).is_none());
        let screen = geometry([800., 600.], [3200, 2400], 1.);
        let mut view = View::default();
        view.change(Zoom(f64::NAN, None), screen);
        view.change(Actual(Some([0., f64::INFINITY])), screen);
        view.change(Pan([f64::NAN, 3.]), screen);
        assert_eq!(view, View::default());
    }
}
