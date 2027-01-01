//! A preview is window-local. Only a matching release can produce a seek.
use iris_app::{Action, LoadId, Player};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::controls) struct Range {
    load: LoadId,
    pub(super) duration: Duration,
}

impl Range {
    pub(super) fn current(player: &Player, load: LoadId) -> Option<Self> {
        if !player.is_current(load) {
            return None;
        }
        let duration = player.state().duration.filter(|t| !t.is_zero())?;
        Some(Self { load, duration })
    }

    pub(in crate::ui::controls) fn at(self, ratio: f32) -> Duration {
        if ratio.is_nan() || ratio <= 0. {
            return Duration::ZERO;
        }
        // Preserve exact endpoints even if seconds round up to 2^64 in f64.
        if ratio >= 1. {
            return self.duration;
        }
        Duration::try_from_secs_f64(self.duration.as_secs_f64() * f64::from(ratio))
            .unwrap_or(self.duration)
            .min(self.duration)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Preview {
    pub range: Range,
    pub ratio: f32,
    pub width: f32,
    pub pressed: bool,
    pub dragged: bool,
    pub fine: Option<Scale>,
    pointer: f32,
}

/// A short slider can still borrow space above the clocks on either side.
/// Clamp the card to the viewport, independently of the seek hit area.
#[derive(Clone, Copy, Default)]
pub(super) struct Placement {
    pub left: f32,
    pub width: f32,
    pub picture: bool,
}

impl Placement {
    pub(super) fn above(p: Preview, origin: f32, top: f32, viewport: f32) -> Self {
        if ![origin, top, viewport].iter().all(|n| n.is_finite()) || viewport < 84. || top < 52. {
            return Self::default();
        }
        let preferred = if p.fine.is_some() { 272. } else { 208. };
        let width = p.width.clamp(144., preferred).min(viewport - 16.);
        let local = if width <= p.width {
            p.label_left(width)
        } else {
            p.pointer * p.width - width / 2.
        };
        let left = (origin + local).clamp(8., (viewport - 8. - width).max(8.)) - origin;
        let picture = width >= 144. && top >= if p.fine.is_some() { 306. } else { 242. };
        Self {
            left,
            width,
            picture,
        }
    }
}

/// Keep the point under the initial click fixed at either end of the file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Scale {
    pub start: Duration,
    pub end: Duration,
}

impl Scale {
    fn new(range: Range, anchor: f32) -> Self {
        let width = (range.duration / 8).min(Duration::from_secs(30));
        let start = range
            .at(anchor)
            .saturating_sub(width.mul_f64(f64::from(anchor)))
            .min(range.duration - width);
        Self {
            start,
            end: start + width,
        }
    }

    fn at(self, pointer: f32) -> Duration {
        if !pointer.is_finite() || pointer <= 0. || self.end <= self.start {
            return self.start;
        }
        if pointer >= 1. {
            return self.end;
        }
        let span = self.end - self.start;
        let delta = Duration::try_from_secs_f64(span.as_secs_f64() * f64::from(pointer))
            .unwrap_or(span)
            .min(span);
        self.start.saturating_add(delta).min(self.end)
    }
}

impl Preview {
    pub(super) fn at(self) -> Duration {
        self.target(self.pointer)
    }

    fn target(self, pointer: f32) -> Duration {
        self.fine
            .map_or_else(|| self.range.at(pointer), |scale| scale.at(pointer))
    }

    pub(super) fn pointer(self) -> f32 {
        self.pointer
    }

    pub(super) fn label_left(self, label_width: f32) -> f32 {
        (self.pointer * self.width - label_width / 2.).clamp(0., (self.width - label_width).max(0.))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Pointer {
    Hover,
    Press,
    Fine,
    Drag,
}

#[derive(Default)]
pub(super) struct Scrub {
    pub(super) preview: Option<Preview>,
}

impl Scrub {
    pub(super) fn point(
        &mut self,
        event: Pointer,
        range: Range,
        ratio: Option<f32>,
        width: f32,
    ) -> bool {
        // Entering with a held button must not start or revive a drag.
        if matches!(event, Pointer::Drag)
            && self.preview.is_none_or(|p| !p.pressed || p.range != range)
        {
            return false;
        }
        let next = ratio
            .filter(|r| {
                !range.duration.is_zero() && r.is_finite() && width.is_finite() && width > 0.
            })
            .map(|ratio| {
                let pointer = ratio.clamp(0., 1.);
                let fine = match event {
                    Pointer::Fine if range.duration >= Duration::from_millis(8) => {
                        Some(Scale::new(range, pointer))
                    }
                    Pointer::Drag => self.preview.and_then(|p| p.fine),
                    _ => None,
                };
                let ratio = fine.map_or(pointer, |s| {
                    s.at(pointer).div_duration_f64(range.duration) as f32
                });
                let dragged = matches!(event, Pointer::Drag)
                    && self
                        .preview
                        .is_some_and(|p| p.dragged || p.pointer != pointer);
                Preview {
                    range,
                    ratio,
                    pointer,
                    width,
                    fine,
                    dragged,
                    pressed: !matches!(event, Pointer::Hover),
                }
            });
        let changed = self.preview != next;
        self.preview = next;
        changed
    }

    pub(super) fn pressed(&self) -> bool {
        self.preview.is_some_and(|p| p.pressed)
    }

    pub(super) fn cancel(&mut self) -> bool {
        self.preview.take().is_some()
    }

    pub(super) fn release(&mut self, current: Option<Range>, ratio: Option<f32>) -> Option<Action> {
        let preview = self.preview.take()?;
        let ratio = ratio.filter(|v| v.is_finite())?.clamp(0., 1.);
        (preview.pressed && current == Some(preview.range))
            .then(|| Action::Seek(preview.target(ratio)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::State;

    fn open(player: &mut Player) -> Range {
        let id = player.open("test".into()).unwrap().id();
        assert_eq!(Range::current(player, id), None);
        player.observe(
            id,
            State {
                position: Duration::from_secs(3),
                duration: Some(Duration::from_secs(20)),
                ..State::default()
            },
        );
        Range::current(player, id).unwrap()
    }

    fn press(range: Range) -> Scrub {
        let mut pointer = Scrub::default();
        assert!(pointer.point(Pointer::Press, range, Some(0.25), 200.));
        pointer
    }

    #[test]
    fn preview_never_seeks_and_release_uses_the_final_pointer() {
        let mut player = Player::default();
        let range = open(&mut player);
        let mut pointer = press(range);
        assert_eq!(
            range.at(pointer.preview.unwrap().ratio),
            Duration::from_secs(5)
        );
        assert!(pointer.point(Pointer::Drag, range, Some(0.5), 200.));
        assert_eq!(
            range.at(pointer.preview.unwrap().ratio),
            Duration::from_secs(10)
        );
        assert_eq!(player.state().position, Duration::from_secs(3));
        assert_eq!(
            pointer.release(Some(range), Some(0.75)),
            Some(Action::Seek(Duration::from_secs(15)))
        );
        assert_eq!(pointer.release(Some(range), Some(0.75)), None);
    }

    #[test]
    fn click_submits_one_seek_without_advancing_the_observed_clock() {
        let mut player = Player::default();
        let range = open(&mut player);
        let mut pointer = press(range);
        let mut received = Vec::new();
        for _ in 0..2 {
            if let Some(action) = pointer.release(Range::current(&player, range.load), Some(0.25)) {
                assert!(player.submit(action, |command| {
                    received.push((command.id(), command.action()));
                    true
                }));
            }
        }
        assert_eq!(
            received,
            [(range.load, Action::Seek(Duration::from_secs(5)))]
        );
        assert_eq!(player.state().position, Duration::from_secs(3));
    }

    #[test]
    fn hover_cancel_and_missed_releases_cannot_commit() {
        let range = open(&mut Player::default());
        let mut pointer = Scrub::default();
        assert!(pointer.point(Pointer::Hover, range, Some(0.25), 200.));
        assert!(!pointer.point(Pointer::Drag, range, Some(0.25), 200.));
        assert_eq!(pointer.release(Some(range), Some(0.5)), None);
        pointer = press(range);
        assert!(pointer.pressed());
        assert!(pointer.cancel());
        assert!(!pointer.pressed());
        assert!(!pointer.point(Pointer::Drag, range, Some(0.75), 200.));
        assert_eq!(pointer.release(Some(range), Some(0.75)), None);
        assert_eq!(press(range).release(Some(range), None), None);
        assert_eq!(press(range).release(Some(range), Some(f32::NAN)), None);
        assert_eq!(press(range).release(None, Some(0.75)), None);
    }

    #[test]
    fn a_new_load_or_range_rejects_the_old_gesture_even_for_the_same_file() {
        let mut player = Player::default();
        let first = open(&mut player);
        player.observe(
            first.load,
            State {
                duration: Some(Duration::from_secs(10)),
                ..player.state()
            },
        );
        assert_eq!(
            press(first).release(Range::current(&player, first.load), Some(0.5)),
            None
        );
        let second = open(&mut player);
        assert_eq!(Range::current(&player, first.load), None);
        assert_eq!(press(first).release(Some(second), Some(0.5)), None);
        player.close();
        assert_eq!(Range::current(&player, second.load), None);
    }

    #[test]
    fn fine_drag_preserves_anchor_shows_local_range_and_commits_once() {
        let mut player = Player::default();
        let range = open(&mut player);
        let mut scrub = Scrub::default();
        assert!(scrub.point(Pointer::Fine, range, Some(0.25), 800.));
        let start = scrub.preview.unwrap();
        assert_eq!(start.at(), Duration::from_secs(5));
        assert_eq!(start.fine.unwrap().start, Duration::from_millis(4375));
        assert_eq!(start.fine.unwrap().end, Duration::from_millis(6875));
        assert!(scrub.point(Pointer::Drag, range, Some(0.75), 800.));
        let next = scrub.preview.unwrap();
        assert_eq!(next.pointer(), 0.75);
        assert_eq!(next.fine, start.fine);
        assert_eq!(next.at(), Duration::from_millis(6250));
        assert_eq!(player.state().position, Duration::from_secs(3));
        assert_eq!(
            scrub.release(Some(range), Some(0.5)),
            Some(Action::Seek(Duration::from_millis(5625)))
        );
        assert!(scrub.release(Some(range), Some(1.)).is_none());
    }

    #[test]
    fn fine_scale_never_exceeds_a_long_file_or_accepts_a_stale_pointer() {
        let range = Range {
            duration: Duration::MAX,
            ..open(&mut Player::default())
        };
        for anchor in [0., 0.25, 0.5, 0.75, 1.] {
            let mut scrub = Scrub::default();
            assert!(scrub.point(Pointer::Fine, range, Some(anchor), 17.));
            let preview = scrub.preview.unwrap();
            assert_eq!(preview.at(), range.at(anchor));
            let scale = preview.fine.unwrap();
            assert_eq!(scale.end - scale.start, Duration::from_secs(30));
            assert!(scale.end <= range.duration);
            assert!(scrub.release(None, Some(anchor)).is_none());
        }
        let mut scrub = Scrub::default();
        assert!(!scrub.point(Pointer::Fine, range, Some(0.1), f32::NAN));
        assert!(!scrub.point(Pointer::Fine, range, Some(f32::NAN), 120.));
        assert!(scrub.preview.is_none());
    }

    #[test]
    fn short_slider_positions_the_tip_between_both_viewport_edges() {
        let range = open(&mut Player::default());
        let mut p = press(range).preview.unwrap();
        p.width = 32.;
        for left in [0., 28., 280.] {
            let tip = Placement::above(p, left, 200., 320.);
            assert!(tip.left + left >= 8.);
            assert!(tip.left + left + tip.width <= 312.);
            assert!(!tip.picture);
        }
        assert!(Placement::above(p, 0., 360., 320.).picture);
        assert_eq!(Placement::above(p, 0., 50., 320.).width, 0.);
    }

    #[test]
    fn narrow_preview_and_endpoints_stay_in_bounds() {
        let range = open(&mut Player::default());
        let mut preview = press(range).preview.unwrap();
        assert_eq!(preview.label_left(60.), 20.);
        preview.pointer = 0.;
        assert_eq!(preview.label_left(60.), 0.);
        preview.pointer = 1.;
        assert_eq!(preview.label_left(60.), 140.);
        preview.width = 32.;
        assert_eq!(preview.label_left(60.), 0.);
        assert_eq!(range.at(0.), Duration::ZERO);
        assert_eq!(range.at(1.), range.duration);
        assert_eq!(
            Range {
                duration: Duration::MAX,
                ..range
            }
            .at(1.),
            Duration::MAX
        );
    }

    #[test]
    fn negative_nan_and_zero_duration_ratios_never_panic_or_jump_to_eof() {
        let range = open(&mut Player::default());
        for low in [-1.0_f32, -0.001, f32::NAN, f32::NEG_INFINITY] {
            assert_eq!(range.at(low), Duration::ZERO);
        }
        for high in [1.001_f32, f32::INFINITY] {
            assert_eq!(range.at(high), range.duration);
        }
        let s = Scale {
            start: Duration::from_secs(5),
            end: Duration::from_secs(15),
        };
        assert_eq!(
            (s.at(-0.5), s.at(f32::NAN), s.at(1.5)),
            (s.start, s.start, s.end)
        );
        let max_s = Scale {
            start: Duration::MAX - Duration::from_secs(10),
            end: Duration::MAX,
        };
        assert_eq!(max_s.at(1.2), Duration::MAX);
        let zero = Range {
            duration: Duration::ZERO,
            ..range
        };
        let mut scrub = Scrub::default();
        assert!(!scrub.point(Pointer::Press, zero, Some(0.5), 200.) && scrub.preview.is_none());
    }
}
