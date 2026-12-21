//! Local video cut points are one-shot seeks. Only a real backend EOF may settle or advance.

use std::path::{Path, PathBuf};
use std::time::Instant;

use iris_core::library::{self, Kind};
use iris_core::player::{Command, PlaybackState};
use iris_core::store::FolderSkip;

use super::{PlaybackOrchestrator, SessionPort};

pub(super) struct FolderPlayback {
    generation: u64,
    file: PathBuf,
    // None is an unreadable profile, distinct from two disabled cut points.
    rule: Option<FolderSkip>,
    opening: bool,
    previous: Option<(f64, Instant)>,
    outro_sent: bool,
    pub(super) unseekable: bool,
    // Positions already in the channel can still describe playback before a user seek.
    pub(super) awaiting_seek: bool,
}

impl FolderPlayback {
    pub(super) fn interrupt(&mut self) {
        self.opening = false;
        self.previous = None;
    }

    fn target(&mut self, state: &PlaybackState, position: f64, now: Instant) -> Option<f64> {
        let rule = self.rule?;
        let intro = f64::from(rule.intro_seconds);
        let end = state.duration - f64::from(rule.outro_seconds);
        if !state.duration.is_finite()
            || end - intro < 1.0
            || !position.is_finite()
            || position < 0.0
            || position >= state.duration
        {
            self.previous = None;
            return None;
        }

        if std::mem::take(&mut self.opening) && position < intro {
            return Some(intro);
        }

        // A seek, a paused frame, an edit or the first sample in a new file cannot
        // constitute playback through the cut point. Allow for coalesced position ticks.
        let (before, at) = self.previous.replace((position, now))?;
        let elapsed = now.saturating_duration_since(at).as_secs_f64().min(2.0);
        if !self.outro_sent
            && rule.outro_seconds > 0
            && before < end
            && position >= end
            && position - before <= 1.0 + elapsed * state.speed
        {
            self.outro_sent = true;
            return Some(state.duration);
        }
        None
    }
}

impl<S: SessionPort> PlaybackOrchestrator<S> {
    /// Called only after a successful local open. Each item in a mixed queue
    /// uses the exact parent of the file the session opened.
    pub(crate) fn bind_folder_skip(
        &mut self,
        resume: f64,
        lookup: impl FnOnce(&Path) -> Option<FolderSkip>,
    ) {
        self.folder_playback = None;
        let Some(file) = self.session.current() else {
            return;
        };
        if self.session.kind() != Some(Kind::Video)
            || library::kind_of(file) != Some(Kind::Video)
            || !file.is_absolute()
            || library::is_slow_network_path(file)
            || self.session.has_scoped_stream()
            || !self.session.may_share_current_identity()
            || self.session.state().is_live
        {
            return;
        }
        let Some(folder) = file.parent() else { return };
        let rule = lookup(folder);
        self.folder_playback = Some(FolderPlayback {
            generation: self.load.committed_generation,
            file: file.to_owned(),
            rule,
            opening: rule.is_some_and(|r| resume < f64::from(r.intro_seconds)),
            previous: None,
            outro_sent: false,
            unseekable: false,
            awaiting_seek: false,
        });
    }

    pub(crate) fn forget_folder_skip(&mut self) {
        self.folder_playback = None;
    }

    pub(crate) fn current_folder_skip(&self) -> Option<(&Path, Option<FolderSkip>)> {
        let active = self.folder_playback.as_ref()?;
        if active.generation != self.load.committed_generation
            || self.session.current()? != active.file
            || self.session.kind() != Some(Kind::Video)
            || self.session.is_failed()
            || self.session.state().is_live
        {
            return None;
        }
        Some((active.file.parent()?, active.rule))
    }

    pub(crate) fn update_folder_skip(&mut self, rule: Option<FolderSkip>) -> bool {
        if let Some(active) = self.folder_playback.as_mut()
            && active.rule != rule
        {
            // Changing a preference never jumps the playing video retroactively.
            active.rule = rule;
            active.interrupt();
            return true;
        }
        false
    }

    pub(super) fn apply_folder_skip(&mut self, position: Option<f64>, blocked: bool, now: Instant) {
        let Some(active) = self.folder_playback.as_mut() else {
            return;
        };
        let st = self.session.state();
        if st.loop_file || st.ab_start.is_some() || st.ab_end.is_some() {
            active.interrupt();
            return;
        }
        if blocked
            || self.load.pending_path.is_some()
            || active.awaiting_seek
            || active.unseekable
            || !self.session.is_loaded()
            || st.buffering
            || st.paused
            || st.ended
            || st.is_live
            || active.generation != self.load.committed_generation
            || self.session.current() != Some(active.file.as_path())
            || self.session.kind() != Some(Kind::Video)
            || self.session.is_failed()
        {
            active.previous = None;
            return;
        }
        if let Some(position) = position
            && let Some(target) = active.target(st, position, now)
            && self.session.execute(Command::SeekAbsolute(target)).is_err()
        {
            // The attempt is consumed even on rejection. Let normal playback continue.
            log::warn!("automatic folder skip seek failed");
        }
    }
}
