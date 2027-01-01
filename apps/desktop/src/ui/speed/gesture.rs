//! Keyboard timing only. The player owns the rate to restore, and the window
//! owns the timer, focus, modal state and media generation.
use std::time::{Duration, Instant};

pub(super) const DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Right,
    Direct,
}

impl Key {
    pub(super) fn parse(name: &str) -> Option<Self> {
        match name {
            "right" => Some(Self::Right),
            "d" | "D" => Some(Self::Direct),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    Pass,
    Consume,
    Arm,
    Boost,
    Seek,
    Restore,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Hold {
    #[default]
    Idle,
    Pending(Instant),
    Active(Key),
    Suppressed(Key),
}

impl Hold {
    pub(super) fn press(&mut self, key: Key, repeat: bool, eligible: bool, now: Instant) -> Effect {
        match *self {
            Self::Suppressed(k) if k == key && repeat => return Effect::Consume,
            Self::Suppressed(k) if k == key => *self = Self::Idle,
            Self::Active(Key::Direct) if key == Key::Right => return Effect::Pass,
            Self::Active(_) | Self::Pending(_) => return Effect::Consume,
            _ => {}
        }
        if !eligible {
            return Effect::Pass;
        }
        if repeat {
            return Effect::Consume;
        }
        match key {
            Key::Right => {
                *self = Self::Pending(now);
                Effect::Arm
            }
            Key::Direct => {
                *self = Self::Active(key);
                Effect::Boost
            }
        }
    }

    pub(super) fn timeout(&mut self, armed: Instant) -> Effect {
        if *self != Self::Pending(armed) {
            return Effect::Pass;
        }
        *self = Self::Active(Key::Right);
        Effect::Boost
    }

    pub(super) fn release(&mut self, key: Key, now: Instant) -> Effect {
        let effect = match *self {
            Self::Pending(start) if key == Key::Right => {
                // A delayed UI timer must not turn a long press into a seek.
                if now.saturating_duration_since(start) < DELAY {
                    Effect::Seek
                } else {
                    Effect::Consume
                }
            }
            Self::Active(k) if key == k => Effect::Restore,
            Self::Suppressed(k) if key == k => Effect::Consume,
            _ => return Effect::Pass,
        };
        *self = Self::Idle;
        effect
    }

    pub(super) fn cancel(&mut self) {
        *self = match *self {
            Self::Pending(_) => Self::Suppressed(Key::Right),
            Self::Active(key) => Self::Suppressed(key),
            other => other,
        };
    }

    pub(super) fn clear_suppressed(&mut self) {
        if matches!(self, Self::Suppressed(_)) {
            *self = Self::Idle;
        }
    }
}

#[derive(Default)]
pub(super) struct Ramp {
    direction: i16,
    last: Option<Instant>,
    first_repeat: Option<Instant>,
    carry: u32,
}

impl Ramp {
    /// Accumulate thousandths of a percentage point. Never multiply the
    /// platform's initial repeat delay or round a coarse step into a fine one.
    pub(super) fn step(&mut self, direction: i16, step: i16, repeat: bool, now: Instant) -> i16 {
        if !repeat {
            *self = Self {
                direction,
                last: Some(now),
                ..Self::default()
            };
            return direction * step;
        }
        if self.direction != direction {
            return 0;
        }
        let Some(last) = self.last.replace(now) else {
            return 0;
        };
        let gap = now.saturating_duration_since(last).as_millis();
        let max_gap = if self.first_repeat.is_some() {
            600
        } else {
            1200
        };
        if gap > max_gap {
            self.first_repeat = None;
            self.carry = 0;
            return direction * step;
        }
        let Some(start) = self.first_repeat else {
            self.first_repeat = Some(now);
            return direction * step.max(2);
        };
        let rate = match (step, now.saturating_duration_since(start).as_millis()) {
            (1, 0..350) => 70,
            (1, 350..850) => 160,
            (1, _) => 320,
            (_, 0..500) => 100,
            _ => 200,
        };
        self.carry += rate * gap.clamp(5, 400) as u32;
        let unit = step as u32 * 1000;
        let count = self.carry / unit;
        self.carry %= unit;
        direction * step * count as i16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_waits_for_its_release_but_a_late_timer_never_seeks() {
        let t = Instant::now();
        let mut hold = Hold::default();
        assert_eq!(Key::parse("right"), Some(Key::Right));
        assert_eq!(Key::parse("left"), None);
        assert_eq!(Key::parse("D"), Some(Key::Direct));
        assert_eq!(hold.press(Key::Right, false, false, t), Effect::Pass);
        assert_eq!(hold.press(Key::Right, true, false, t), Effect::Pass);
        assert_eq!(hold.press(Key::Right, false, true, t), Effect::Arm);
        assert_eq!(hold.press(Key::Right, true, true, t), Effect::Consume);
        assert_eq!(hold.release(Key::Direct, t), Effect::Pass);
        assert_eq!(
            hold.release(Key::Right, t + Duration::from_millis(299)),
            Effect::Seek
        );
        let next = t + Duration::from_secs(1);
        assert_eq!(hold.press(Key::Right, false, true, next), Effect::Arm);
        assert_eq!(hold.timeout(t), Effect::Pass);
        assert_eq!(
            hold.release(Key::Right, next + Duration::from_millis(300)),
            Effect::Consume
        );
        assert_eq!(hold.timeout(next), Effect::Pass);
    }

    #[test]
    fn both_triggers_ignore_repeats_and_only_their_own_key_releases() {
        let t = Instant::now();
        for (key, other) in [(Key::Right, Key::Direct), (Key::Direct, Key::Right)] {
            let mut hold = Hold::default();
            let down = hold.press(key, false, true, t);
            if key == Key::Right {
                assert_eq!(down, Effect::Arm);
                assert_eq!(hold.timeout(t), Effect::Boost);
            } else {
                assert_eq!(down, Effect::Boost);
            }
            assert_eq!(hold.press(key, true, true, t), Effect::Consume);
            assert_eq!(hold.release(other, t), Effect::Pass);
            assert_eq!(hold.release(key, t + DELAY), Effect::Restore);
            assert_eq!(hold.release(key, t + DELAY), Effect::Pass);
        }
    }

    #[test]
    fn interruption_never_leaves_a_timer_tap_or_repeat_for_the_next_load() {
        let t = Instant::now();
        for initial in [Hold::Pending(t), Hold::Active(Key::Right)] {
            let mut hold = initial;
            hold.cancel();
            assert_eq!(hold.timeout(t), Effect::Pass);
            assert_eq!(hold.press(Key::Right, true, false, t), Effect::Consume);
            assert_eq!(hold.press(Key::Right, true, true, t), Effect::Consume);
            assert_eq!(hold.release(Key::Right, t), Effect::Consume);
            assert_eq!(hold.press(Key::Right, false, true, t), Effect::Arm);
            hold.cancel();
            // A blur may never deliver key-up. A fresh keydown still works.
            assert_eq!(hold.press(Key::Right, false, true, t), Effect::Arm);
            hold.cancel();
            assert_eq!(hold.press(Key::Right, false, false, t), Effect::Pass);
            assert_eq!(hold.press(Key::Right, true, false, t), Effect::Pass);
            hold.cancel();
            hold.clear_suppressed();
            assert_eq!(hold, Hold::Idle);
        }
    }

    #[test]
    fn tap_steps_and_held_ramp_respect_the_configured_increment() {
        let mut ramp = Ramp::default();
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        assert_eq!(ramp.step(1, 1, true, t), 0);
        assert_eq!(ramp.step(1, 1, false, t), 1);
        assert_eq!(ramp.step(1, 1, true, ms(500)), 2);
        assert_eq!(ramp.step(1, 1, true, ms(530)), 2);
        assert_eq!(ramp.step(1, 1, true, ms(930)), 64);
        assert_eq!(ramp.step(1, 1, true, ms(1430)), 128);
        assert_eq!(ramp.step(1, 1, true, ms(2500)), 1);
        for step in [5, 10, 25] {
            assert_eq!(ramp.step(-1, step, false, t), -step);
            assert_eq!(ramp.step(-1, step, true, ms(500)), -step);
            assert_eq!(ramp.step(-1, step, true, ms(530)), 0);
            assert_eq!(ramp.step(-1, step, true, ms(750)), -(25 / step) * step);
        }
    }
}
