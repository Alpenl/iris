//! External captions follow the confirmed playback clock. The media worker
//! owns both selected tracks and supplies a bounded, inert audio card.
mod music;
pub(crate) mod style;
mod text;
pub use text::{MAX_SUBTITLE_BYTES, SubtitleTrack};

use crate::{Error, Playback, TrackName};
use SubtitleSlot::{Primary, Secondary};
use iris_base::text::has_disallowed_multiline_char;
use iris_core::{Action, Command, LoadId, SubtitleAction, SubtitleSlot};
use std::{
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

const MAX_TRACKS: usize = 8;
const MAX_DELAY_MS: i32 = 60_000;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct SubtitleSnapshot {
    /// Load-local, non-reused track identifiers. No filename or URL.
    pub tracks: Vec<u32>,
    /// Subtitle tracks inside the file. The player draws the chosen one into
    /// the picture, in place of a primary external track.
    pub embedded: Arc<[TrackName]>,
    pub embedded_selected: Option<u32>,
    /// What the chosen embedded track says now. `None` for picture tracks.
    pub embedded_text: Option<Arc<str>>,
    pub selected: [Option<u32>; 2],
    pub delay_ms: i32,
    /// Primary cues take precedence. Offset is already applied.
    pub previous: Option<Duration>,
    pub next: Option<Duration>,
    pub primary: Option<Arc<str>>,
    pub secondary: Option<Arc<str>>,
    pub song: Option<music::Song>,
}

// Update derives Debug. Caption text is private even when it is visible.
impl fmt::Debug for SubtitleSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubtitleSnapshot")
            .field("tracks", &self.tracks)
            .field("embedded_selected", &self.embedded_selected)
            .field("selected", &self.selected)
            .field("delay_ms", &self.delay_ms)
            .finish_non_exhaustive()
    }
}

/// Keep the normal bounded Command channel and its reserved receipts. A large
/// non-Copy payload lives only until its matching command claims it.
#[derive(Clone, Default)]
pub(crate) struct SubtitleInput {
    waiting: Arc<Mutex<Vec<(Command, SubtitleTrack)>>>,
}

impl SubtitleInput {
    fn enqueue(
        &self,
        command: Command,
        track: SubtitleTrack,
        send: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !matches!(
            command.action(),
            Action::Subtitle(SubtitleAction::Attach(_))
        ) {
            return Err(Error::Open);
        }
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        // At most one pending attachment per slot. Never replace a grant
        // behind an already accepted command.
        if waiting
            .iter()
            .any(|(pending, _)| pending.action() == command.action())
        {
            return Err(Error::Busy);
        }
        send()?;
        waiting.push((command, track));
        Ok(())
    }

    fn take(&self, command: Command) -> Option<SubtitleTrack> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let index = waiting
            .iter()
            .position(|(expected, _)| *expected == command)?;
        Some(waiting.swap_remove(index).1)
    }
}

impl Playback {
    pub fn send_subtitle(&self, command: Command, track: SubtitleTrack) -> Result<(), Error> {
        self.shared
            .subtitle_input
            .enqueue(command, track, || self.send(command))
    }
}

/// Optional file tags, never a source for a subsequent load operation.
pub(super) fn register(client: &iris_mpv::Mpv) {
    for (i, name) in music::PROPERTIES.into_iter().enumerate() {
        // An unavailable metadata property must not prevent playback.
        let _ = client.observe_property(0x120 + i as u64, name, iris_mpv::Format::Str);
    }
}

#[derive(Default)]
pub(super) struct Subtitles {
    owner: Option<LoadId>,
    input: SubtitleInput,
    tracks: Vec<(u32, SubtitleTrack)>,
    last_id: u32,
    embedded: Arc<[TrackName]>,
    showing: Option<u32>,
    saying: Option<Arc<str>>,
    embedded_changed: bool,
    selected: [Option<u32>; 2],
    delay_ms: i32,
    tags: music::Tags,
}

impl Subtitles {
    pub(super) fn new(id: LoadId, input: SubtitleInput) -> Self {
        Self {
            owner: Some(id),
            input,
            ..Self::default()
        }
    }

    pub(super) fn apply(&mut self, command: Command) -> bool {
        if self.owner != Some(command.id()) {
            return false;
        }
        let Action::Subtitle(action) = command.action() else {
            return false;
        };
        match action {
            SubtitleAction::Attach(slot) => {
                let Some(track) = self.input.take(command) else {
                    return false;
                };
                let Some(id) = self.insert(track) else {
                    return false;
                };
                self.select(slot, Some(id));
            }
            SubtitleAction::Select(slot, id) => {
                if id.is_some_and(|id| !self.tracks.iter().any(|(key, _)| *key == id)) {
                    return false;
                }
                self.select(slot, id);
            }
            SubtitleAction::Swap => self.selected.swap(0, 1),
            SubtitleAction::Remove(id) => return self.remove(id),
            SubtitleAction::DelayByMs(ms) => {
                if self.tracks.is_empty() && self.embedded.is_empty() {
                    return false;
                }
                self.delay_ms = self
                    .delay_ms
                    .saturating_add(ms)
                    .clamp(-MAX_DELAY_MS, MAX_DELAY_MS);
            }
            SubtitleAction::ResetDelay => self.delay_ms = 0,
            SubtitleAction::Embedded(id) => {
                if id.is_some_and(|id| !self.embedded.iter().any(|track| track.id == id)) {
                    return false;
                }
                if id.is_some() {
                    self.selected[0] = None;
                }
            }
        }
        true
    }

    /// The property write that brings the player's own subtitle in line with
    /// an action that was just applied.
    pub(super) fn player_write(&self, action: SubtitleAction) -> Option<[String; 3]> {
        let (name, value) = match action {
            SubtitleAction::DelayByMs(_) | SubtitleAction::ResetDelay => (
                "sub-delay",
                format!("{:.3}", f64::from(self.delay_ms) / 1000.),
            ),
            SubtitleAction::Embedded(id) if id != self.showing => (
                "sid",
                id.map_or_else(|| "no".to_owned(), |id| id.to_string()),
            ),
            // Two primary lines would cover each other.
            _ if self.selected[0].is_some() && self.showing.is_some() => ("sid", "no".to_owned()),
            _ => return None,
        };
        Some(["set".to_owned(), name.to_owned(), value])
    }

    pub(super) fn embedded_tracks(&mut self, tracks: &[iris_mpv::Track]) {
        let tracks: Arc<[_]> = tracks.iter().map(TrackName::new).collect();
        if self.embedded != tracks {
            self.embedded = tracks;
            self.embedded_changed = true;
        }
        if self.tracks.is_empty() && self.embedded.is_empty() {
            self.delay_ms = 0;
        }
    }

    pub(super) fn embedded_selected(&mut self, id: Option<u32>) {
        if self.showing != id {
            self.showing = id;
            self.embedded_changed = true;
        }
    }

    pub(super) fn embedded_text(&mut self, text: &str) {
        let text = text.trim();
        let usable = !text.is_empty()
            && text.len() <= text::MAX_DISPLAY
            && !has_disallowed_multiline_char(text);
        let text = usable.then_some(text);
        if self.saying.as_deref() != text {
            self.saying = text.map(Arc::from);
            self.embedded_changed = true;
        }
    }

    pub(super) fn take_embedded_change(&mut self) -> bool {
        std::mem::take(&mut self.embedded_changed)
    }

    fn insert(&mut self, track: SubtitleTrack) -> Option<u32> {
        let id = self.last_id.checked_add(1)?;
        let bytes = self.tracks.iter().map(|(_, t)| t.bytes).sum::<usize>();
        let cues = self
            .tracks
            .iter()
            .map(|(_, t)| t.cue_count())
            .sum::<usize>();
        if self.tracks.len() >= MAX_TRACKS
            || bytes + track.bytes > MAX_SUBTITLE_BYTES
            || cues + track.cue_count() > text::MAX_CUES
            || (track.plain.is_some() && !self.tags.audio)
        {
            return None;
        }
        self.last_id = id;
        self.tracks.push((id, track));
        Some(id)
    }

    fn remove(&mut self, id: u32) -> bool {
        let Some(index) = self.tracks.iter().position(|(key, _)| *key == id) else {
            return false;
        };
        self.tracks.remove(index);
        if self.tags.embedded == Some(id) {
            self.tags.embedded = None;
        }
        for slot in &mut self.selected {
            if *slot == Some(id) {
                *slot = None;
            }
        }
        if self.tracks.is_empty() && self.embedded.is_empty() {
            self.delay_ms = 0;
        }
        true
    }

    fn select(&mut self, slot: SubtitleSlot, id: Option<u32>) {
        let index = match slot {
            Primary => 0,
            Secondary => 1,
        };
        if id.is_some() && id == self.selected[1 - index] {
            self.selected.swap(0, 1);
        } else {
            self.selected[index] = id;
        }
    }

    fn display_time(&self, start: i64) -> Duration {
        let millis = start.saturating_add(i64::from(self.delay_ms));
        Duration::from_millis(u64::try_from(millis).unwrap_or(0))
    }

    pub(super) fn snapshot(&self, position: Duration) -> SubtitleSnapshot {
        if self.tracks.is_empty()
            && self.embedded.is_empty()
            && !self.tags.audio
            && self.delay_ms == 0
        {
            return SubtitleSnapshot::default();
        }
        let embedded_selected = self
            .showing
            .filter(|id| self.embedded.iter().any(|track| track.id == *id));
        if self.selected == [None, None] {
            return SubtitleSnapshot {
                tracks: self.tracks.iter().map(|&(id, _)| id).collect(),
                embedded: Arc::clone(&self.embedded),
                embedded_selected,
                embedded_text: embedded_selected.and(self.saying.clone()),
                selected: self.selected,
                delay_ms: self.delay_ms,
                previous: None,
                next: None,
                primary: None,
                secondary: None,
                song: self.song([None, None], &[], None, None, None),
            };
        }
        // Keep the source timeline signed. A positive user delay can bring
        // an early LRC cue back into the playable range.
        let origin = -i64::from(self.delay_ms);
        let clock = i64::try_from(position.as_millis())
            .ok()
            .and_then(|ms| ms.checked_add(origin));
        let get = |id: Option<u32>| {
            let id = id?;
            self.tracks
                .iter()
                .find(|(key, _)| *key == id)
                .map(|(_, track)| track)
        };
        let [primary, secondary] = self.selected.map(get);
        let primary_timed = primary.filter(|track| track.plain.is_none());
        let secondary_timed = secondary.filter(|track| track.plain.is_none());
        let (reference, ref_is_primary) = match primary_timed {
            Some(track) => (Some(track), true),
            None => (secondary_timed, false),
        };
        let starts = reference.map_or(&[][..], |track| track.starts.as_slice());
        // Both offsets can put many starts before the medium. Only the
        // cue actually visible at zero can be reached by seeking to zero.
        // Its identity may precede a short, overlapping cue that already ended.
        let skipped = if starts.first().is_none_or(|&t| t >= origin) {
            0
        } else {
            starts.partition_point(|&t| t < origin)
        };
        let starts = &starts[skipped..];
        let clipped = reference
            .filter(|_| skipped != 0)
            .and_then(|track| track.seek_point(origin, origin).map(|point| point.0))
            .filter(|&t| t < origin);
        let point_with_idx = reference.and_then(|track| track.seek_point_index(clock?, origin));
        let point = point_with_idx.map(|(at, restored, _)| (at, restored));
        let current = point.map(|point| point.0);
        let display_time = |&start: &i64| self.display_time(start);
        let before_pos = starts.partition_point(|start| display_time(start) < position);
        let mut before = before_pos;
        if let Some(active) = current
            && starts[..before].last() == Some(&active)
        {
            // Skip the currently spoken cue, including equal-time entries.
            // An older line restored after an overlap isn't a new start.
            let at = display_time(&active);
            while before > 0 && display_time(&starts[before - 1]) >= at {
                before -= 1;
            }
        }
        let after = if starts
            .get(before_pos)
            .is_none_or(|start| display_time(start) > position)
        {
            before_pos
        } else {
            before_pos
                + 1
                + starts[before_pos + 1..].partition_point(|s| display_time(s) <= position)
        };
        let ref_text = reference
            .zip(point_with_idx)
            .map(|(track, (_, _, idx))| track.cue_text(idx));
        let (primary_text, secondary_text) = if ref_is_primary {
            (ref_text, secondary.and_then(|track| track.at(clock?)))
        } else {
            (primary.and_then(|track| track.at(clock?)), ref_text)
        };
        SubtitleSnapshot {
            tracks: self.tracks.iter().map(|&(id, _)| id).collect(),
            embedded: Arc::clone(&self.embedded),
            embedded_selected,
            embedded_text: embedded_selected.and(self.saying.clone()),
            selected: self.selected,
            delay_ms: self.delay_ms,
            previous: before
                .checked_sub(1)
                .map(|i| display_time(&starts[i]))
                .or_else(|| {
                    clipped
                        .filter(|&t| !position.is_zero() && Some(t) != current)
                        .map(|_| Duration::ZERO)
                }),
            next: starts.get(after).map(display_time),
            primary: primary_text,
            secondary: secondary_text,
            song: self.song([primary, secondary], starts, clipped, clock, point),
        }
    }
}

#[cfg(test)]
mod playback_test;
#[cfg(test)]
mod song_tests;
#[cfg(test)]
mod tests;
