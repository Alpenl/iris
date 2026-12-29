//! Playback rules. No engine, window, filesystem or persistence handles.
#![forbid(unsafe_code)]

mod time_parse;

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// Process-local identity. Two windows opening the same file must never accept
/// one another's frames, even if both are on their first request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadId(u64);

impl LoadId {
    fn next(sequence: &AtomicU64) -> Option<Self> {
        sequence
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()
            .map(Self)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Empty,
    Opening,
    Playing,
    Paused,
    Ended,
    Failed,
    Closed,
}

/// Only the media clock can confirm progress, pause and end-of-file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub position: Duration,
    pub duration: Option<Duration>,
    pub paused: bool,
    pub ended: bool,
    pub volume: u8,
}

impl State {
    /// Parse against the observed clock at submission, never a speculative seek.
    pub fn jump(&self, input: &str) -> Option<Action> {
        let total = self.duration?;
        let position = time_parse::parse_jump_timestamp(
            input,
            self.position.as_secs_f64(),
            total.as_secs_f64(),
        )?;
        Duration::try_from_secs_f64(position)
            .ok()
            .map(|t| Action::Seek(t.min(total)))
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            position: Duration::ZERO,
            duration: None,
            paused: false,
            ended: false,
            volume: 100,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    Replay,
    Seek(Duration),
    Volume(u8),
}

/// Constructed only for the current live session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    id: LoadId,
    action: Action,
}

impl Command {
    pub fn id(self) -> LoadId {
        self.id
    }

    pub fn action(self) -> Action {
        self.action
    }
}

#[derive(Default)]
pub struct Session {
    active: Option<LoadId>,
    phase: Phase,
    state: State,
}

impl Session {
    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn begin(&mut self) -> Option<LoadId> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(1);
        if self.phase == Phase::Closed {
            return None;
        }
        let id = LoadId::next(&SEQUENCE)?;
        self.active = Some(id);
        self.state = State {
            volume: self.state.volume,
            ..State::default()
        };
        self.phase = Phase::Opening;
        Some(id)
    }

    pub fn is_current(&self, id: LoadId) -> bool {
        self.active == Some(id)
    }

    pub fn observe(&mut self, id: LoadId, mut state: State) -> bool {
        if !self.is_current(id) {
            return false;
        }
        state.duration = state.duration.filter(|d| !d.is_zero());
        state.volume = state.volume.min(100);
        if let Some(length) = state.duration {
            state.position = state.position.min(length);
        }
        self.phase = if state.ended {
            Phase::Ended
        } else if state.paused {
            Phase::Paused
        } else {
            Phase::Playing
        };
        self.state = state;
        true
    }

    pub fn command(&self, action: Action) -> Option<Command> {
        let id = self.active?;
        if self.phase == Phase::Opening {
            return None;
        }
        let action = match action {
            Action::Toggle if self.state.ended => Action::Replay,
            Action::Seek(position) => Action::Seek(position.min(self.state.duration?)),
            Action::Volume(volume) => Action::Volume(volume.min(100)),
            other => other,
        };
        Some(Command { id, action })
    }

    pub fn fail(&mut self, id: LoadId) -> bool {
        if !self.is_current(id) {
            return false;
        }
        self.active = None;
        self.phase = Phase::Failed;
        true
    }

    pub fn close(&mut self) -> bool {
        self.active = None;
        std::mem::replace(&mut self.phase, Phase::Closed) != Phase::Closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_requires_a_real_duration_and_does_not_optimistically_seek() {
        let mut state = State::default();
        assert_eq!(state.jump("45%"), None);
        state.duration = Some(Duration::from_secs(10));
        state.position = Duration::from_secs(3);
        for spec in ["00:06", "+3", "60%", "6.0"] {
            assert_eq!(state.jump(spec), Some(Action::Seek(Duration::from_secs(6))));
        }
        for bad in ["时间", "00:60", "10.001", "0x00", "NaN", "1e5"] {
            assert_eq!(state.jump(bad), None, "{bad}");
        }
        assert_eq!(state.jump("-30"), Some(Action::Seek(Duration::ZERO)));
        assert_eq!(state.position, Duration::from_secs(3));
    }

    #[test]
    fn generation_never_wraps_or_revives_a_closed_session() {
        let sequence = AtomicU64::new(u64::MAX - 1);
        assert!(LoadId::next(&sequence).is_some());
        assert!(LoadId::next(&sequence).is_none());
        let mut session = Session::default();
        let request = session.begin().unwrap();
        assert!(session.fail(request));
        assert!(session.close());
        assert!(session.begin().is_none());
    }

    #[test]
    fn input_is_bounded_and_cannot_advance_the_clock() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        assert!(session.command(Action::Toggle).is_none());
        assert!(session.observe(id, State::default()));
        assert!(session.command(Action::Seek(Duration::ZERO)).is_none());
        let end = Duration::from_secs(5);
        assert!(session.observe(
            id,
            State {
                duration: Some(end),
                ..State::default()
            }
        ));
        assert_eq!(
            session
                .command(Action::Seek(Duration::MAX))
                .unwrap()
                .action(),
            Action::Seek(end)
        );
        assert_eq!(
            session.command(Action::Volume(255)).unwrap().action(),
            Action::Volume(100)
        );
        assert_eq!(session.state().position, Duration::ZERO);
        assert!(session.observe(
            id,
            State {
                ended: true,
                ..session.state()
            }
        ));
        assert_eq!(
            session.command(Action::Toggle).unwrap().action(),
            Action::Replay
        );
        assert!(session.fail(id));
        assert!(!session.observe(id, State::default()));
        assert!(session.command(Action::Toggle).is_none());
    }
}
