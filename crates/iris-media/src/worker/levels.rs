//! mpv volume is cubic in amplitude below unity. Boost retains mpv's own scale.
use iris_core::{Action, AudioLevels, MAX_AUDIO_DELAY_MS, State};
use std::time::{Duration, Instant};

pub(super) fn mpv_volume(level: u8) -> f64 {
    let level = f64::from(level);
    if level < 100. {
        100. * (level / 100.).cbrt()
    } else {
        level
    }
}

pub(super) fn volume(value: f64) -> Option<u8> {
    value.is_finite().then(|| {
        let level = if value < 100. {
            100. * (value.max(0.) / 100.).powi(3)
        } else {
            value
        };
        (level.round() as u8).min(AudioLevels::limit(true))
    })
}

pub(super) fn delay_ms(seconds: f64) -> Option<i16> {
    seconds.is_finite().then(|| {
        let ms = (seconds * 1000.).round() as i16;
        ms.clamp(-MAX_AUDIO_DELAY_MS, MAX_AUDIO_DELAY_MS)
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Write {
    Volume(u8),
    Muted(bool),
    Boost(bool),
    Delay(i16),
    Speed(u16),
    Pitch(bool),
}

impl Write {
    pub(super) fn send(self, client: &iris_mpv::Mpv, id: u64) -> bool {
        match self {
            Self::Volume(v) => client.set_property_f64_with_reply(id, "volume", mpv_volume(v)),
            Self::Muted(m) => {
                client.command_with_reply(id, &["set", "mute", if m { "yes" } else { "no" }])
            }
            Self::Boost(b) => {
                client.command_with_reply(id, &["set", "volume-max", if b { "200" } else { "100" }])
            }
            Self::Delay(ms) => {
                client.set_property_f64_with_reply(id, "audio-delay", f64::from(ms) / 1000.)
            }
            Self::Speed(s) => client.set_property_f64_with_reply(id, "speed", f64::from(s) / 100.),
            Self::Pitch(b) => client.command_with_reply(
                id,
                &[
                    "set",
                    "audio-pitch-correction",
                    if b { "yes" } else { "no" },
                ],
            ),
        }
        .is_ok()
    }

    fn confirmed(self, state: &State) -> bool {
        match self {
            Self::Volume(level) => state.volume == level,
            Self::Muted(muted) => state.muted == muted,
            Self::Boost(enabled) => state.volume_boost == enabled,
            Self::Delay(ms) => state.audio_delay_ms == ms,
            Self::Speed(percent) => state.speed_percent == percent,
            Self::Pitch(enabled) => state.pitch_correction == enabled,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Progress {
    Send(Write),
    Wait,
    Done,
    Reject,
}

/// Do not unmute the old gain while lowering it, or lower a ceiling before
/// the current gain is safe. Each write needs its own receipt and observation.
pub(super) struct Change {
    pub(super) action: Action,
    current: Write,
    then: Option<Write>,
    sent: bool,
    deadline: Instant,
}

impl Change {
    pub(super) fn new(action: Action, state: &State, now: Instant) -> Option<Self> {
        let (current, then) = match action {
            Action::Volume(v) if v <= state.volume_limit() => (
                Write::Volume(v),
                (v > 0 && state.muted).then_some(Write::Muted(false)),
            ),
            Action::Mute(muted) => (Write::Muted(muted), None),
            Action::VolumeBoost(false) if state.volume > AudioLevels::limit(false) => (
                Write::Volume(AudioLevels::limit(false)),
                Some(Write::Boost(false)),
            ),
            Action::VolumeBoost(enabled) => (Write::Boost(enabled), None),
            Action::AudioDelayMs(ms) => (Write::Delay(ms), None),
            Action::SpeedPercent(percent) => (Write::Speed(percent), None),
            Action::PitchCorrection(enabled) => (Write::Pitch(enabled), None),
            _ => return None,
        };
        Some(Self {
            action,
            current,
            then,
            sent: false,
            deadline: now + Duration::from_secs(3),
        })
    }

    pub(super) fn poll(&mut self, state: &State, pending: bool, now: Instant) -> Progress {
        if now >= self.deadline {
            return Progress::Reject;
        }
        if pending {
            return Progress::Wait;
        }
        if self.sent {
            if !self.current.confirmed(state) {
                return Progress::Wait;
            }
            let Some(next) = self.then.take() else {
                return Progress::Done;
            };
            self.current = next;
        }
        self.sent = true;
        Progress::Send(self.current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amplitude_below_unity_and_boost_above_roundtrip_without_drift() {
        assert!((mpv_volume(20) - 58.480_354_764).abs() < 1e-6);
        assert_eq!(mpv_volume(150), 150.);
        for v in 0..=200 {
            assert_eq!(volume(mpv_volume(v)), Some(v));
        }
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(volume(invalid), None);
            assert_eq!(delay_ms(invalid), None);
        }
        assert_eq!(volume(-1.), Some(0));
        assert_eq!(volume(300.), Some(200));
        assert_eq!(delay_ms(-0.015), Some(-15));
        assert_eq!(delay_ms(0.0501), Some(50));
        assert_eq!(delay_ms(f64::MAX), Some(10_000));
    }

    #[test]
    fn positive_volume_waits_for_both_gain_and_receipt_before_unmuting() {
        let now = Instant::now();
        let mut state = State {
            muted: true,
            ..State::default()
        };
        let mut change = Change::new(Action::Volume(33), &state, now).unwrap();
        assert_eq!(
            change.poll(&state, false, now),
            Progress::Send(Write::Volume(33))
        );
        assert_eq!(change.poll(&state, false, now), Progress::Wait);
        state.volume = 33;
        assert_eq!(change.poll(&state, true, now), Progress::Wait);
        assert_eq!(
            change.poll(&state, false, now),
            Progress::Send(Write::Muted(false))
        );
        assert_eq!(change.poll(&state, false, now), Progress::Wait);
        state.muted = false;
        assert_eq!(change.poll(&state, false, now), Progress::Done);
    }

    #[test]
    fn disabling_boost_never_unmutes_and_a_stale_level_cannot_reenable_it() {
        let now = Instant::now();
        let mut state = State {
            volume: 170,
            muted: true,
            volume_boost: true,
            ..State::default()
        };
        let mut change = Change::new(Action::VolumeBoost(false), &state, now).unwrap();
        assert_eq!(
            change.poll(&state, false, now),
            Progress::Send(Write::Volume(100))
        );
        state.volume = 100;
        assert_eq!(
            change.poll(&state, false, now),
            Progress::Send(Write::Boost(false))
        );
        state.volume_boost = false;
        assert_eq!(change.poll(&state, false, now), Progress::Done);
        assert!(Change::new(Action::Volume(170), &state, now).is_none());
        let mut zero = Change::new(Action::Volume(0), &state, now).unwrap();
        assert_eq!(
            zero.poll(&state, false, now),
            Progress::Send(Write::Volume(0))
        );
        state.volume = 0;
        assert_eq!(zero.poll(&state, false, now), Progress::Done);
    }

    #[test]
    fn a_missing_readback_cannot_block_the_queue_forever() {
        let now = Instant::now();
        let state = State::default();
        let mut change = Change::new(Action::AudioDelayMs(-50), &state, now).unwrap();
        assert_eq!(
            change.poll(&state, false, now),
            Progress::Send(Write::Delay(-50))
        );
        assert_eq!(change.poll(&state, false, now), Progress::Wait);
        assert_eq!(
            change.poll(&state, false, now + Duration::from_secs(4)),
            Progress::Reject
        );
    }
}
