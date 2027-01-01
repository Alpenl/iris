//! One player per window. Only the application can commit a result to its session.
#![forbid(unsafe_code)]

pub mod account;
mod audio;
pub mod diagnostics;
pub mod document;
pub mod download;
pub mod feed;
pub mod feedback;
mod open;
mod queue;
pub mod resources;
pub mod resume;
pub mod shortcuts;
pub mod transport_target;

pub use feedback::{FeedbackError, FeedbackPreview};
pub use open::{LocalBatch, LocalInput, LocalItem, OpenIntent, file_intent, is_video};
pub use queue::{PlaybackMode, QueueAction, QueueStep, playlist};

pub use iris_core::{
    AbLoop, Action, AudioTrack, Chapter, Command, DeinterlaceMode, Hwdec, LoadId, Phase, Receipt,
    State, VideoAction, VideoAdjustments,
};
use iris_core::{AudioLevels, Session};
pub use iris_core::{SubtitleAction, SubtitleSlot, audio_output, locale};
use std::path::{Path, PathBuf};

/// Reserve when a play request or control is issued. File verification and
/// media delivery can finish in the opposite order in another window.
fn playback_order() -> Option<u64> {
    static NEXT: iris_base::rt::CheckedIdCounter = iris_base::rt::CheckedIdCounter::new(1);
    NEXT.next()
}

/// The desktop adapter grants a single local input. No path is kept in the UI snapshot.
pub struct OpenRequest {
    id: LoadId,
    order: u64,
    path: PathBuf,
    levels: AudioLevels,
}

impl OpenRequest {
    pub fn id(&self) -> LoadId {
        self.id
    }
    pub fn volume(&self) -> u8 {
        self.levels.volume
    }
    pub fn levels(&self) -> AudioLevels {
        self.levels
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Releasing a shortcut and accepting an explicit rate both supersede the
/// boost. Keep the original target until the replacement reaches the backend.
#[derive(Clone, Copy)]
enum Boost {
    Held(u16),
    Releasing(u16),
    Retry(u16),
}

#[derive(Default)]
pub struct Player {
    session: Session,
    queue: queue::Queue,
    eof_handled: bool,
    audio: audio::AudioRequests,
    requested_speed: Option<(Command, u16)>,
    boost: Option<Boost>,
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
        self.begin_ordered(path, playback_order()?)
    }

    fn begin_ordered(&mut self, path: PathBuf, order: u64) -> Option<OpenRequest> {
        let (levels, id) = (
            self.audio.begin(self.session.state()),
            self.session.begin()?,
        );
        (self.requested_speed, self.eof_handled, self.boost) = (None, false, None);
        Some(OpenRequest {
            id,
            order,
            path,
            levels,
        })
    }

    pub fn is_current(&self, id: LoadId) -> bool {
        self.session.is_current(id)
    }

    pub fn observe(&mut self, id: LoadId, state: State) -> bool {
        if !self.session.observe(id, state) {
            return false;
        }
        self.queue.confirm();
        if !state.ended {
            self.eof_handled = false;
        }
        self.audio.observe(id, self.session.state());
        true
    }

    pub fn state(&self) -> State {
        self.session.state()
    }

    /// Compose rapid adjustments against accepted requests, without changing
    /// the visible state or the media clock ahead of backend observations.
    pub fn adjust_speed(&self, points: i16) -> Action {
        let base = match self.boost {
            Some(Boost::Held(base) | Boost::Retry(base)) => base,
            _ => self
                .requested_speed
                .map_or(self.state().speed_percent, |(_, speed)| speed),
        };
        Action::SpeedPercent(base.saturating_add_signed(points))
    }

    /// Holding a shortcut does not replace an explicit rate, even when the
    /// last requested step has reached the queue but not the playback clock.
    pub fn begin_speed_boost(&mut self, percent: u16, send: impl FnOnce(Command) -> bool) -> bool {
        if self.phase() != Phase::Playing
            || matches!(self.boost, Some(Boost::Held(_) | Boost::Retry(_)))
        {
            return false;
        }
        let base = self
            .requested_speed
            .map_or(self.state().speed_percent, |(_, speed)| speed);
        if !self.submit(Action::SpeedPercent(percent), send) {
            return false;
        }
        self.boost = Some(Boost::Held(base));
        true
    }

    /// Keep ownership of the restore target if the command queue is full.
    /// Opening a new file or accepting an explicit rate cancels this restore.
    pub fn end_speed_boost(&mut self, send: impl FnOnce(Command) -> bool) -> bool {
        let Some(Boost::Held(base) | Boost::Retry(base)) = self.boost else {
            return true;
        };
        self.submit(Action::SpeedPercent(base), send)
    }

    pub fn command(&self, action: Action) -> Option<Command> {
        self.session.command(action)
    }

    /// A queued volume change takes effect on the next file even if opened
    /// before the old backend's observation arrives. The UI still shows the
    /// observed level, never a speculative clock or successful action.
    pub fn submit(&mut self, action: Action, send: impl FnOnce(Command) -> bool) -> bool {
        let Some(command) = self.command(action).filter(|&c| send(c)) else {
            return false;
        };
        self.audio.submit(command, self.state());
        if let Action::SpeedPercent(percent) = command.action() {
            self.requested_speed = Some((command, percent));
            self.boost = match self.boost {
                Some(Boost::Held(base)) => Some(Boost::Releasing(base)),
                _ => None,
            };
        }
        true
    }

    /// Return true only when the caller should retry a failed boost restore.
    /// A second backend refusal must not trigger an unbounded command loop.
    pub fn settle(&mut self, receipt: Receipt) -> bool {
        let command = receipt.command();
        if !self.is_current(command.id()) {
            return false;
        }
        self.audio.settle(command, self.state());
        if self
            .requested_speed
            .is_some_and(|(pending, _)| pending == command)
        {
            self.requested_speed = None;
            match self.boost {
                Some(Boost::Held(_)) if matches!(receipt, Receipt::Rejected(_)) => {
                    self.boost = None;
                }
                Some(Boost::Releasing(base)) => {
                    if matches!(receipt, Receipt::Rejected(_)) {
                        self.boost = Some(Boost::Retry(base));
                        return true;
                    }
                    self.boost = None;
                }
                _ => {}
            }
        }
        false
    }

    pub fn failed(&mut self, id: LoadId) -> bool {
        self.session.fail(id) && {
            self.audio.failed(id);
            (self.requested_speed, self.boost) = (None, None);
            true
        }
    }

    /// Revoke deliveries first. The desktop then detaches and releases the backend.
    pub fn close(&mut self) -> bool {
        self.queue = queue::Queue::default();
        self.audio.clear_pending();
        (self.requested_speed, self.boost) = (None, None);
        self.session.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_queue_switch_keeps_window_levels_but_revokes_the_previous_loads_controls() {
        let batch =
            LocalBatch::route(["clip.mkv", "still.png"].map(|p| LocalInput::File(p.into())));
        let mut player = Player::default();
        let first = player.open_batch(&batch, 0).unwrap().id();
        assert!(player.observe(
            first,
            State {
                volume_boost: true,
                volume: 130,
                speed_percent: 125,
                chapter: Some(Chapter {
                    ordinal: 1,
                    count: 2
                }),
                ab_loop: AbLoop::Start(Duration::from_secs(1)),
                duration: Some(Duration::from_secs(10)),
                can_step_frames: true,
                ..State::default()
            }
        ));
        let rotate = Action::Video(VideoAction::RotateClockwise);
        assert_eq!(player.command(rotate).unwrap().id(), first);
        let mut held = None;
        assert!(player.begin_speed_boost(250, |cmd| {
            held = Some(cmd);
            true
        }));
        assert!(player.submit(Action::Mute(true), |_| true));
        assert!(player.submit(Action::AudioDelayMs(150), |_| true));
        let Some(QueueAction::Open(next)) = player.step_queue(QueueStep::Next) else {
            panic!("expected the next row")
        };
        let levels = next.levels();
        assert_eq!(levels.volume, 130);
        assert!(levels.muted && levels.volume_boost);
        assert_eq!(player.queue_row(), Some(0));
        assert!(!player.settle(Receipt::Rejected(held.unwrap())));
        assert!(player.end_speed_boost(|_| panic!("old hold")));
        assert!(player.observe(
            next.id(),
            State {
                still_image: true,
                paused: true,
                volume: levels.volume,
                muted: levels.muted,
                volume_boost: levels.volume_boost,
                ..State::default()
            }
        ));
        assert_eq!(player.queue_row(), Some(1));
        assert_eq!(player.state().ab_loop, AbLoop::Off);
        assert_eq!(player.state().chapter, None);
        assert_eq!(player.adjust_audio_delay(0), Action::AudioDelayMs(0));
        assert_eq!(player.adjust_speed(0), Action::SpeedPercent(100));
        let still_rotate = player.command(rotate).unwrap();
        assert_eq!(still_rotate.id(), next.id());
        assert_eq!(still_rotate.action(), rotate);
        for stale in [
            Action::Video(VideoAction::CycleAspect),
            Action::Video(VideoAction::ZoomIn),
            Action::NextChapter,
            Action::CycleAbLoop,
            Action::Mute(false),
        ] {
            assert!(player.command(stale).is_none());
        }
    }
}
