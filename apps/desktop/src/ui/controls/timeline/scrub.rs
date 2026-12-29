//! A preview is window-local. Only a matching release can produce a seek.
use iris_app::{Action, LoadId, Player};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::controls) struct Range {
    load: LoadId,
    duration: Duration,
}

impl Range {
    pub(super) fn current(player: &Player, load: LoadId) -> Option<Self> {
        if !player.is_current(load) {
            return None;
        }
        Some(Self {
            load,
            duration: player.state().duration?,
        })
    }

    pub(in crate::ui::controls) fn at(self, ratio: f32) -> Duration {
        // Preserve exact endpoints even if seconds round up to 2^64 in f64.
        if ratio == 1. {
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
}

impl Preview {
    pub(super) fn label_left(self, label_width: f32) -> f32 {
        (self.ratio * self.width - label_width / 2.).clamp(0., (self.width - label_width).max(0.))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Pointer {
    Hover,
    Press,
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
        let next = ratio.map(|ratio| Preview {
            range,
            ratio,
            width,
            pressed: !matches!(event, Pointer::Hover),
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
            .then(|| Action::Seek(preview.range.at(ratio)))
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
    fn narrow_preview_and_endpoints_stay_in_bounds() {
        let range = open(&mut Player::default());
        let mut preview = press(range).preview.unwrap();
        assert_eq!(preview.label_left(60.), 20.);
        preview.ratio = 0.;
        assert_eq!(preview.label_left(60.), 0.);
        preview.ratio = 1.;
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
}
