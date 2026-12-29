//! Playback rules. No engine, window, filesystem or persistence handles.
#![forbid(unsafe_code)]

/// Monotonic within one player. Never identify an open by the file name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadId(u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Empty,
    Opening,
    Failed,
    Closed,
}

#[derive(Default)]
pub struct Session {
    generation: u64,
    phase: Phase,
}

impl Session {
    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn begin(&mut self) -> Option<LoadId> {
        if self.phase == Phase::Closed {
            return None;
        }
        self.generation = self.generation.checked_add(1)?;
        self.phase = Phase::Opening;
        Some(LoadId(self.generation))
    }

    pub fn fail(&mut self, id: LoadId) -> bool {
        if id.0 != self.generation || self.phase != Phase::Opening {
            return false;
        }
        self.phase = Phase::Failed;
        true
    }

    pub fn close(&mut self) -> bool {
        std::mem::replace(&mut self.phase, Phase::Closed) != Phase::Closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_never_wraps_or_revives_a_closed_session() {
        let mut session = Session {
            generation: u64::MAX - 1,
            phase: Phase::Empty,
        };
        let request = session.begin().unwrap();
        assert!(session.begin().is_none());
        assert!(session.fail(request));
        assert!(session.close());
        assert!(session.begin().is_none());
    }
}
