//! Compose audio intents without presenting a queued setting as observed.
use super::{Action, Command, LoadId, Player, State};
use iris_core::AudioLevels;

#[derive(Default)]
pub(super) struct AudioRequests {
    volume: Option<(Command, u8)>,
    // Both an explicit mute and a nonzero volume write can own this intent.
    mute: Option<(Command, bool)>,
    boost: Option<(Command, bool)>,
    delay: Option<(Command, i16)>,
    last_nonzero: Option<u8>,
}

impl AudioRequests {
    fn levels(&self, state: State) -> AudioLevels {
        AudioLevels {
            volume: self.volume.map_or(state.volume, |(_, value)| value),
            muted: self.mute.map_or(state.muted, |(_, value)| value),
            volume_boost: self.boost.map_or(state.volume_boost, |(_, value)| value),
        }
        .bounded()
    }

    pub(super) fn begin(&mut self, state: State) -> AudioLevels {
        self.delay = None;
        self.levels(state)
    }

    pub(super) fn submit(&mut self, command: Command, state: State) {
        let levels = self.levels(state);
        match command.action() {
            Action::Volume(volume) => {
                if levels.volume > 0 {
                    self.last_nonzero = Some(levels.volume);
                }
                self.volume = Some((command, volume));
                if volume > 0 && (levels.muted || self.mute.is_some()) {
                    self.mute = Some((command, false));
                }
            }
            Action::Mute(muted) => self.mute = Some((command, muted)),
            Action::VolumeBoost(enabled) => self.boost = Some((command, enabled)),
            Action::AudioDelayMs(ms) => self.delay = Some((command, ms)),
            _ => {}
        }
    }

    // A coalesced clock can report the first of several equal targets.
    // Only a receipt for the owning command settles that field.
    fn keep(&mut self, keep: impl Fn(Command) -> bool) {
        self.volume = self.volume.filter(|(cmd, _)| keep(*cmd));
        self.mute = self.mute.filter(|(cmd, _)| keep(*cmd));
        self.boost = self.boost.filter(|(cmd, _)| keep(*cmd));
        self.delay = self.delay.filter(|(cmd, _)| keep(*cmd));
    }

    pub(super) fn observe(&mut self, id: LoadId, state: State) {
        // Startup levels transfer to the next file, old command IDs do not.
        self.keep(|cmd| cmd.id() == id);
        self.remember(state);
    }

    fn remember(&mut self, state: State) {
        if state.volume > 0 && self.volume.is_none_or(|(_, v)| v == state.volume) {
            self.last_nonzero = Some(state.volume);
        }
    }

    pub(super) fn settle(&mut self, command: Command, state: State) {
        self.keep(|cmd| cmd != command);
        self.remember(state);
    }

    pub(super) fn failed(&mut self, id: LoadId) {
        self.keep(|cmd| cmd.id() != id);
    }

    pub(super) fn clear_pending(&mut self) {
        self.keep(|_| false);
    }
}

impl Player {
    pub fn adjust_volume(&self, points: i8) -> Action {
        let l = self.audio.levels(self.state());
        Action::Volume(
            l.volume
                .saturating_add_signed(points)
                .min(AudioLevels::limit(l.volume_boost)),
        )
    }

    pub fn toggle_mute(&self) -> Action {
        let l = self.audio.levels(self.state());
        if l.volume == 0 {
            Action::Volume(
                self.audio
                    .last_nonzero
                    .unwrap_or(50)
                    .min(AudioLevels::limit(l.volume_boost)),
            )
        } else {
            Action::Mute(!l.muted)
        }
    }

    pub fn toggle_volume_boost(&self) -> Action {
        Action::VolumeBoost(!self.audio.levels(self.state()).volume_boost)
    }

    pub fn adjust_audio_delay(&self, milliseconds: i16) -> Action {
        Action::AudioDelayMs(
            self.audio
                .delay
                .map_or(self.state().audio_delay_ms, |(_, ms)| ms)
                .saturating_add(milliseconds),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::Receipt;

    fn accepted(player: &mut Player, action: Action) -> Command {
        let mut command = None;
        assert!(player.submit(action, |c| {
            command = Some(c);
            true
        }));
        command.unwrap()
    }

    #[test]
    fn equal_targets_ignore_an_earlier_rejection_or_matching_observation() {
        let mut p = Player::default();
        let id = p.open("clip".into()).unwrap().id();
        let state = State::default();
        assert!(p.observe(id, state));
        let [first, second, third] = [true, false, true].map(|v| accepted(&mut p, Action::Mute(v)));
        assert_ne!(first, third);
        assert!(p.observe(
            id,
            State {
                muted: true,
                ..state
            }
        ));
        p.settle(Receipt::Rejected(first));
        assert!(p.observe(id, state));
        p.settle(Receipt::Applied(second));
        assert_eq!(p.toggle_mute(), Action::Mute(false));
        p.settle(Receipt::Rejected(third));
        assert_eq!(p.toggle_mute(), Action::Mute(true));
    }

    #[test]
    fn merged_rejections_cannot_unmute_or_raise_the_next_file() {
        let mut p = Player::default();
        let id = p.open("clip".into()).unwrap().id();
        let state = State {
            volume: 37,
            muted: true,
            ..State::default()
        };
        assert!(p.observe(id, state));
        let volume = accepted(&mut p, Action::Volume(90));
        let speed = accepted(&mut p, Action::SpeedPercent(150));
        assert!(p.observe(id, state));
        for receipt in [volume, speed].map(Receipt::Rejected) {
            assert!(!p.settle(receipt));
        }
        assert_eq!(p.adjust_speed(0), Action::SpeedPercent(100));
        let next = p.open("next".into()).unwrap();
        assert_eq!(
            next.levels(),
            AudioLevels {
                volume: 37,
                muted: true,
                volume_boost: false
            }
        );
    }

    #[test]
    fn terminal_failure_revokes_unsettled_audio_and_speed_commands() {
        let mut p = Player::default();
        let id = p.open("clip".into()).unwrap().id();
        let state = State {
            volume: 37,
            muted: true,
            ..State::default()
        };
        assert!(p.observe(id, state));
        let volume = accepted(&mut p, Action::Volume(90));
        let speed = accepted(&mut p, Action::SpeedPercent(150));
        assert!(p.failed(id));
        assert!(!p.settle(Receipt::Applied(volume)));
        assert!(!p.settle(Receipt::Rejected(speed)));
        assert_eq!(p.adjust_speed(0), Action::SpeedPercent(100));
        let next = p.open("next".into()).unwrap();
        assert_eq!(
            next.levels(),
            AudioLevels {
                volume: 37,
                muted: true,
                volume_boost: false
            }
        );
    }

    #[test]
    fn zero_restores_the_last_nonzero_level_even_when_muted() {
        let mut p = Player::default();
        let id = p.open("clip".into()).unwrap().id();
        let mut state = State {
            volume: 0,
            ..State::default()
        };
        assert!(p.observe(id, state));
        assert_eq!(p.toggle_mute(), Action::Volume(50));
        state.volume = 72;
        assert!(p.observe(id, state));
        assert!(p.submit(p.toggle_mute(), |cmd| cmd.action() == Action::Mute(true)));
        assert_eq!(p.toggle_mute(), Action::Mute(false));
        assert!(!p.state().muted);
        state.muted = true;
        assert!(p.observe(id, state));
        assert!(p.submit(Action::Volume(0), |_| true));
        state.volume = 0;
        assert!(p.observe(id, state));
        assert_eq!(p.toggle_mute(), Action::Volume(72));
        assert!(p.submit(p.toggle_mute(), |_| true));
        let next = p.open("next".into()).unwrap();
        assert_eq!(next.levels(), AudioLevels::from(72));
        assert!(!p.observe(id, state));
    }

    #[test]
    fn queued_mute_is_applied_before_the_next_file_and_failed_input_is_not() {
        let mut p = Player::default();
        let first = p.open("one".into()).unwrap().id();
        assert!(p.observe(first, State::default()));
        assert!(!p.submit(p.toggle_mute(), |_| false));
        assert_eq!(p.toggle_mute(), Action::Mute(true));
        let old = accepted(&mut p, Action::Mute(true));
        let second = p.open("two".into()).unwrap();
        assert!(second.levels().muted);
        p.settle(Receipt::Rejected(old));
        assert!(p.observe(
            second.id(),
            State {
                muted: true,
                ..State::default()
            }
        ));
        let unmute = accepted(&mut p, Action::Mute(false));
        p.settle(Receipt::Rejected(unmute));
        assert_eq!(p.toggle_mute(), Action::Mute(false));
        let volume = accepted(&mut p, Action::Volume(37));
        assert_eq!(p.toggle_mute(), Action::Mute(true));
        p.settle(Receipt::Rejected(volume));
        assert_eq!(p.toggle_mute(), Action::Mute(false));
    }

    #[test]
    fn rapid_sync_steps_await_observations_and_do_not_cross_loads() {
        let mut p = Player::default();
        let first = p.open("one".into()).unwrap().id();
        assert!(p.observe(first, State::default()));
        let commands = [50, 100, 150].map(|ms| {
            let action = p.adjust_audio_delay(50);
            assert_eq!(action, Action::AudioDelayMs(ms));
            accepted(&mut p, action)
        });
        assert_eq!(p.state().audio_delay_ms, 0);
        assert!(!p.submit(p.adjust_audio_delay(-50), |_| false));
        p.settle(Receipt::Rejected(commands[1]));
        assert_eq!(p.adjust_audio_delay(50), Action::AudioDelayMs(200));
        assert!(p.observe(
            first,
            State {
                audio_delay_ms: 50,
                ..State::default()
            }
        ));
        assert_eq!(p.adjust_audio_delay(-50), Action::AudioDelayMs(100));
        p.settle(Receipt::Rejected(commands[2]));
        assert_eq!(p.adjust_audio_delay(-50), Action::AudioDelayMs(0));
        assert!(p.submit(Action::AudioDelayMs(-15), |_| true));
        let second = p.open("two".into()).unwrap().id();
        assert!(p.observe(second, State::default()));
        assert_eq!(p.adjust_audio_delay(-50), Action::AudioDelayMs(-50));
    }

    #[test]
    fn repeated_ticks_and_coalesced_changes_do_not_replace_the_restore_level() {
        let mut p = Player::default();
        let id = p.open("one".into()).unwrap().id();
        assert!(p.observe(id, State::default()));
        assert!(p.submit(Action::Volume(72), |_| true));
        assert!(p.submit(Action::Volume(0), |_| true));
        assert!(p.observe(id, State::default()));
        assert!(p.observe(
            id,
            State {
                volume: 0,
                ..State::default()
            }
        ));
        assert_eq!(p.toggle_mute(), Action::Volume(72));
    }

    #[test]
    fn failed_ceiling_change_uses_the_actual_gain_after_a_queued_write() {
        for actual in [175, 100] {
            let mut p = Player::default();
            let id = p.open("clip".into()).unwrap().id();
            let mut state = State {
                volume: 155,
                volume_boost: true,
                ..State::default()
            };
            assert!(p.observe(id, state));
            let gain = accepted(&mut p, Action::Volume(175));
            let cap = accepted(&mut p, Action::VolumeBoost(false));
            assert_eq!(p.adjust_volume(-5), Action::Volume(95));
            state.volume = actual;
            assert!(p.observe(id, state));
            p.settle(Receipt::Applied(gain));
            p.settle(Receipt::Rejected(cap));
            assert_eq!(p.adjust_volume(-5), Action::Volume(actual - 5));
        }
    }

    #[test]
    fn disabling_boost_bounds_restored_and_queued_levels() {
        let mut p = Player::default();
        let id = p.open("one".into()).unwrap().id();
        let state = State {
            volume: 165,
            muted: true,
            volume_boost: true,
            ..State::default()
        };
        assert!(p.observe(id, state));
        assert!(p.submit(Action::Volume(0), |_| true));
        assert!(p.submit(p.toggle_volume_boost(), |c| c.action()
            == Action::VolumeBoost(false)));
        assert_eq!(p.toggle_mute(), Action::Volume(100));
        assert!(p.submit(p.toggle_mute(), |_| true));
        let levels = p.open("two".into()).unwrap().levels();
        assert_eq!(levels, AudioLevels::from(100));
    }
}
