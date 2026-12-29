//! One player per window. Only the application can commit a result to its session.
#![forbid(unsafe_code)]

mod open;
mod queue;

pub use open::{LocalBatch, LocalInput, LocalItem, OpenIntent, file_intent};
pub use queue::{PlaybackMode, QueueAction, QueueStep};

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
    queue: queue::Queue,
    eof_handled: bool,
    requested_volume: Option<u8>,
    requested_speed: Option<u16>,
}

impl Player {
    pub fn phase(&self) -> Phase {
        self.session.phase()
    }

    pub fn open(&mut self, path: PathBuf) -> Option<OpenRequest> {
        let request = self.begin(path)?;
        self.queue = queue::Queue::default();
        Some(request)
    }

    fn begin(&mut self, path: PathBuf) -> Option<OpenRequest> {
        let volume = self.requested_volume.unwrap_or(self.session.state().volume);
        let id = self.session.begin()?;
        self.requested_speed = None;
        self.eof_handled = false;
        Some(OpenRequest { id, path, volume })
    }

    pub fn is_current(&self, id: LoadId) -> bool {
        self.session.is_current(id)
    }

    pub fn observe(&mut self, id: LoadId, state: State) -> bool {
        let previous = self.state();
        if !self.session.observe(id, state) {
            return false;
        }
        self.queue.confirm();
        if !state.ended {
            self.eof_handled = false;
        }
        // An unrelated tick can repeat the old value while two opposite steps
        // are still queued. Only a change to the target can settle the intent.
        if previous.volume != state.volume && self.requested_volume == Some(state.volume) {
            self.requested_volume = None;
        }
        if previous.speed_percent != state.speed_percent
            && self.requested_speed == Some(state.speed_percent)
        {
            self.requested_speed = None;
        }
        true
    }

    pub fn state(&self) -> State {
        self.session.state()
    }

    /// Compose rapid adjustments against accepted requests, without changing
    /// the visible state or the media clock ahead of backend observations.
    pub fn adjust_speed(&self, points: i16) -> Action {
        let base = self.requested_speed.unwrap_or(self.state().speed_percent);
        Action::SpeedPercent(base.saturating_add_signed(points))
    }

    pub fn adjust_volume(&self, points: i8) -> Action {
        let base = self.requested_volume.unwrap_or(self.state().volume);
        Action::Volume(base.saturating_add_signed(points))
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
        match command.action() {
            Action::Volume(level) => self.requested_volume = Some(level),
            Action::SpeedPercent(percent) => self.requested_speed = Some(percent),
            _ => {}
        }
        true
    }

    pub fn rejected(&mut self, id: LoadId, action: Action) {
        if !self.is_current(id) {
            return;
        }
        match action {
            Action::Volume(level) if self.requested_volume == Some(level) => {
                self.requested_volume = None
            }
            Action::SpeedPercent(percent) if self.requested_speed == Some(percent) => {
                self.requested_speed = None
            }
            _ => {}
        }
    }

    pub fn failed(&mut self, id: LoadId) -> bool {
        self.session.fail(id)
    }

    /// Revoke deliveries first. The desktop then detaches and releases the backend.
    pub fn close(&mut self) -> bool {
        self.queue = queue::Queue::default();
        self.session.close()
    }
}
