//! One player per window. Only the application can commit a result to its session.
#![forbid(unsafe_code)]

use iris_core::Session;
pub use iris_core::{Action, Command, LoadId, Phase, State};
use std::path::{Path, PathBuf};

/// The desktop adapter grants a single local input. No path is kept in the UI snapshot.
pub struct OpenRequest {
    id: LoadId,
    path: PathBuf,
    volume: u8,
}

impl OpenRequest {
    pub fn id(&self) -> LoadId {
        self.id
    }

    pub fn volume(&self) -> u8 {
        self.volume
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Default)]
pub struct Player {
    session: Session,
    requested_volume: Option<u8>,
}

impl Player {
    pub fn phase(&self) -> Phase {
        self.session.phase()
    }

    pub fn open(&mut self, path: PathBuf) -> Option<OpenRequest> {
        let volume = self.requested_volume.unwrap_or(self.session.state().volume);
        let id = self.session.begin()?;
        Some(OpenRequest { id, path, volume })
    }

    pub fn is_current(&self, id: LoadId) -> bool {
        self.session.is_current(id)
    }

    pub fn observe(&mut self, id: LoadId, state: State) -> bool {
        if !self.session.observe(id, state) {
            return false;
        }
        if self.requested_volume == Some(state.volume) {
            self.requested_volume = None;
        }
        true
    }

    pub fn state(&self) -> State {
        self.session.state()
    }

    pub fn command(&self, action: Action) -> Option<Command> {
        self.session.command(action)
    }

    /// A queued volume change takes effect on the next file even if opened
    /// before the old backend's observation arrives. The UI still shows the
    /// observed level, never a speculative clock or successful action.
    pub fn submit(&mut self, action: Action, send: impl FnOnce(Command) -> bool) -> bool {
        let Some(command) = self.command(action) else {
            return false;
        };
        if !send(command) {
            return false;
        }
        if let Action::Volume(level) = command.action() {
            self.requested_volume = Some(level);
        }
        true
    }

    pub fn rejected(&mut self, id: LoadId, action: Action) {
        if let Action::Volume(level) = action
            && self.requested_volume == Some(level)
            && self.is_current(id)
        {
            self.requested_volume = None;
        }
    }

    pub fn failed(&mut self, id: LoadId) -> bool {
        self.session.fail(id)
    }

    /// Revoke deliveries first. The desktop then detaches and releases the backend.
    pub fn close(&mut self) -> bool {
        self.session.close()
    }
}
