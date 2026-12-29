//! User levels belong to the window. Track choices and sync offsets belong to one load.
use crate::State;

pub const MAX_AUDIO_DELAY_MS: i16 = 10_000;

/// Only these settings may reach a replacement decoder before its first sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioLevels {
    pub volume: u8,
    pub muted: bool,
    pub volume_boost: bool,
}

impl AudioLevels {
    pub fn limit(boost: bool) -> u8 {
        if boost { 200 } else { 100 }
    }

    pub fn bounded(self) -> Self {
        Self {
            volume: self.volume.min(Self::limit(self.volume_boost)),
            ..self
        }
    }
}

impl From<u8> for AudioLevels {
    fn from(volume: u8) -> Self {
        Self {
            volume,
            muted: false,
            volume_boost: false,
        }
        .bounded()
    }
}

impl State {
    pub fn volume_limit(&self) -> u8 {
        AudioLevels::limit(self.volume_boost)
    }

    pub fn silent(&self) -> bool {
        self.muted || self.volume == 0
    }
}

/// Display numbers within one observed track list. A reorder invalidates
/// outstanding choices, even if the track count has not changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioTrack {
    pub ordinal: usize,
    pub count: usize,
    pub revision: u64,
}

impl AudioTrack {
    pub fn includes(self, choice: Self) -> bool {
        self.revision == choice.revision
            && self.count == choice.count
            && (1..=self.count).contains(&choice.ordinal)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Action, AudioTrack, Session, State};

    #[test]
    fn boost_must_be_observed_and_disabling_it_bounds_both_requests_and_readbacks() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        assert!(session.observe(id, State::default()));
        assert!(session.command(Action::VolumeBoost(true)).is_some());
        assert_eq!(
            session.command(Action::Volume(165)).unwrap().action(),
            Action::Volume(100)
        );
        let boosted = State {
            volume: 250,
            volume_boost: true,
            muted: true,
            ..State::default()
        };
        assert!(session.observe(id, boosted));
        assert_eq!(session.state().volume, 200);
        assert_eq!(
            session.command(Action::Volume(255)).unwrap().action(),
            Action::Volume(200)
        );
        assert!(session.observe(
            id,
            State {
                volume_boost: false,
                ..boosted
            }
        ));
        assert_eq!(session.state().volume, 100);
        assert!(session.state().muted);
        assert_eq!(
            session.command(Action::Volume(165)).unwrap().action(),
            Action::Volume(100)
        );
    }

    #[test]
    fn a_track_choice_expires_after_a_reorder_or_a_new_load() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let first = AudioTrack {
            ordinal: 1,
            count: 3,
            revision: 4,
        };
        let select = |ordinal| Action::SelectAudio(AudioTrack { ordinal, ..first });
        let state = State {
            audio: Some(first),
            ..State::default()
        };
        assert!(session.observe(id, state));
        assert_eq!(session.command(select(2)).unwrap().id(), id);
        for invalid in [0, 4, usize::MAX] {
            assert!(session.command(select(invalid)).is_none());
        }
        let reordered = AudioTrack {
            revision: 5,
            ..first
        };
        assert!(session.observe(
            id,
            State {
                audio: Some(reordered),
                ..state
            }
        ));
        assert!(session.command(select(2)).is_none());
        session.begin().unwrap();
        assert!(!session.observe(id, state));
        assert!(session.command(select(2)).is_none());
    }

    #[test]
    fn a_new_file_keeps_mute_and_ceiling_but_clears_sync_and_track() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        assert!(session.observe(
            id,
            State {
                volume: 127,
                volume_boost: true,
                muted: true,
                audio_delay_ms: i16::MIN,
                ..State::default()
            }
        ));
        assert_eq!(session.state().audio_delay_ms, -10_000);
        for (value, expected) in [(i16::MIN, -10_000), (-15, -15), (0, 0), (i16::MAX, 10_000)] {
            assert_eq!(
                session
                    .command(Action::AudioDelayMs(value))
                    .unwrap()
                    .action(),
                Action::AudioDelayMs(expected)
            );
        }
        session.begin().unwrap();
        assert_eq!(session.state().volume, 127);
        assert!(session.state().volume_boost && session.state().muted);
        assert_eq!(session.state().audio_delay_ms, 0);
        assert!(session.command(Action::Mute(false)).is_none());
    }
}
