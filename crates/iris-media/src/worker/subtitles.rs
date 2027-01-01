//! External captions follow the confirmed playback clock. The media worker
//! owns both selected tracks and supplies a bounded, inert audio card.
mod music;
pub(crate) mod style;
mod text;
pub use text::{MAX_SUBTITLE_BYTES, SubtitleTrack};

use crate::{Error, Playback, TrackName};
use SubtitleSlot::Secondary;
use iris_base::text::has_disallowed_multiline_char;
use iris_core::{Action, Command, LoadId, SubtitleAction, SubtitleSlot};
use std::{
    cell::RefCell,
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

const MAX_TRACKS: usize = 8;
const MAX_DELAY_MS: i32 = 60_000;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct SubtitleSnapshot {
    pub tracks: Vec<u32>,
    pub embedded: Arc<[TrackName]>,
    pub embedded_revision: u64,
    pub embedded_selected: Option<u32>,
    pub embedded_text: Option<Arc<str>>,
    pub selected: [Option<u32>; 2],
    pub delay_ms: i32,
    /// Local to this load. A return to the same selection gets a new revision.
    pub line_revision: u64,
    pub previous: Option<Duration>,
    pub next: Option<Duration>,
    pub primary: Option<Arc<str>>,
    pub secondary: Option<Arc<str>>,
    pub song: Option<music::Song>,
}

impl SubtitleSnapshot {
    pub fn select_embedded(&self, id: Option<u32>) -> SubtitleAction {
        SubtitleAction::Embedded {
            id,
            revision: self.embedded_revision,
        }
    }

    /// The native decoder owns the cue list for an embedded primary.
    /// An external secondary may still be visible alongside it.
    pub fn seek_line(&self, forward: bool, duration: Option<Duration>) -> Option<SubtitleAction> {
        let duration = duration?;
        let adjacent = if forward { self.next } else { self.previous };
        (self.line_revision != u64::MAX
            && !duration.is_zero()
            && (self.embedded_selected.is_some() || adjacent.is_some_and(|at| at < duration)))
        .then_some(SubtitleAction::SeekLine {
            revision: self.line_revision,
            forward,
        })
    }
}

// Update derives Debug. Caption text is private even when it is visible.
impl fmt::Debug for SubtitleSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubtitleSnapshot")
            .field("tracks", &self.tracks)
            .field("embedded_revision", &self.embedded_revision)
            .field("line_revision", &self.line_revision)
            .field("embedded_selected", &self.embedded_selected)
            .field("selected", &self.selected)
            .field("delay_ms", &self.delay_ms)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Default)]
pub(crate) struct SubtitleInput {
    waiting: Arc<Mutex<Vec<(Command, SubtitleTrack)>>>,
}

impl SubtitleInput {
    pub(super) fn enqueue(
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
        let i = waiting
            .iter()
            .position(|(expected, _)| *expected == command)?;
        Some(waiting.swap_remove(i).1)
    }
}

impl Playback {
    pub fn send_subtitle(&self, command: Command, track: SubtitleTrack) -> Result<(), Error> {
        self.shared
            .subtitle_input
            .enqueue(command, track, || self.send(command))
    }
}

pub(super) fn register(client: &iris_mpv::Mpv) {
    for (i, name) in music::PROPERTIES.into_iter().enumerate() {
        let _ = client.observe_property(0x120 + i as u64, name, iris_mpv::Format::Str);
    }
}

struct CachedSnapshot {
    from: Duration,
    until: Duration,
    snapshot: SubtitleSnapshot,
}

/// Hold a single validated edit until the native command and selected sid
/// agree. A refusal drops the edit, leaving both displayed tracks intact.
pub(super) enum Edit {
    Select([Option<u32>; 2]),
    Attach(SubtitleSlot, SubtitleTrack),
    Embedded(Option<u32>, u64),
    DisableRevokedTrack,
    Remove(u32),
    Delay(i32),
}

impl Edit {
    /// None leaves the native player alone. Some(None) turns its track off.
    fn sid(&self) -> Option<Option<u32>> {
        match self {
            Self::Embedded(id, _) => Some(*id),
            Self::Select([Some(_), _])
            | Self::Attach(SubtitleSlot::Primary, _)
            | Self::DisableRevokedTrack => Some(None),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Subtitles {
    owner: Option<LoadId>,
    input: SubtitleInput,
    tracks: Vec<(u32, SubtitleTrack)>,
    last_id: u32,
    embedded: Arc<[TrackName]>,
    embedded_revision: u64,
    showing: Option<u32>,
    saying: Option<Arc<str>>,
    embedded_changed: bool,
    selected: [Option<u32>; 2],
    line_revision: u64,
    delay_ms: i32,
    tags: music::Tags,
    cache: RefCell<Option<CachedSnapshot>>,
}

impl Subtitles {
    pub(super) fn new(id: LoadId, input: SubtitleInput) -> Self {
        Self {
            owner: Some(id),
            input,
            ..Self::default()
        }
    }

    #[inline]
    pub(super) fn invalidate_cache(&self) {
        *self.cache.borrow_mut() = None;
    }

    fn selection_changed(&mut self) {
        self.line_revision = self.line_revision.saturating_add(1);
        self.invalidate_cache();
    }

    pub(super) fn resolve_line(
        &self,
        action: SubtitleAction,
        position: Duration,
        duration: Option<Duration>,
    ) -> Option<Action> {
        let SubtitleAction::SeekLine { forward, .. } = action else {
            return None;
        };
        let shown = self.snapshot(position);
        if shown.seek_line(forward, duration) != Some(action) {
            return None;
        }
        if shown.embedded_selected.is_some() {
            Some(Action::Subtitle(action))
        } else {
            (if forward { shown.next } else { shown.previous }).map(Action::Seek)
        }
    }

    pub(super) fn prepare(&self, command: Command) -> Option<Edit> {
        if self.owner != Some(command.id()) {
            return None;
        }
        let Action::Subtitle(action) = command.action() else {
            return None;
        };
        Some(match action {
            SubtitleAction::SeekLine { .. } => return None,
            SubtitleAction::Attach(slot) => {
                let track = self.input.take(command)?;
                self.admit(&track)?;
                Edit::Attach(slot, track)
            }
            SubtitleAction::Select(slot, id) => {
                if id.is_some_and(|id| !self.tracks.iter().any(|(key, _)| *key == id)) {
                    return None;
                }
                Edit::Select(self.selection(slot, id))
            }
            SubtitleAction::Swap => Edit::Select([self.selected[1], self.selected[0]]),
            SubtitleAction::Remove(id) => Edit::Remove(id),
            SubtitleAction::DelayByMs(ms) => {
                if self.tracks.is_empty() && self.embedded.is_empty() {
                    return None;
                }
                Edit::Delay(
                    self.delay_ms
                        .saturating_add(ms)
                        .clamp(-MAX_DELAY_MS, MAX_DELAY_MS),
                )
            }
            SubtitleAction::ResetDelay => Edit::Delay(0),
            SubtitleAction::Embedded { id, revision } => {
                if revision == u64::MAX
                    || revision != self.embedded_revision
                    || id.is_some_and(|id| !self.embedded.iter().any(|t| t.id == id))
                {
                    return None;
                }
                Edit::Embedded(id, revision)
            }
        })
    }

    pub(super) fn player_write(&self, edit: &Edit) -> Option<[String; 3]> {
        let (name, value) = match edit {
            Edit::Delay(ms) if *ms != self.delay_ms => {
                ("sub-delay", format!("{:.3}", f64::from(*ms) / 1000.))
            }
            _ => {
                let id = edit.sid()?;
                if id == self.showing {
                    return None;
                }
                (
                    "sid",
                    id.map_or_else(|| "no".to_owned(), |id| id.to_string()),
                )
            }
        };
        Some(["set".to_owned(), name.to_owned(), value])
    }

    pub(super) fn revoked(&self, edit: &Edit) -> bool {
        matches!(edit, Edit::Embedded(Some(_), revision) if *revision != self.embedded_revision)
    }

    pub(super) fn confirmed(&self, edit: &Edit) -> bool {
        !self.revoked(edit) && edit.sid().is_none_or(|id| id == self.showing)
    }

    pub(super) fn commit(&mut self, edit: Edit) -> bool {
        if self.revoked(&edit) {
            return false;
        }
        let before = self.selected;
        match edit {
            Edit::Attach(slot, track) => {
                let Some(id) = self.insert(track) else {
                    return false;
                };
                self.selected = self.selection(slot, Some(id));
            }
            Edit::Select(selected) => self.selected = selected,
            Edit::Embedded(Some(_), _) => self.selected[0] = None,
            Edit::Embedded(None, _) => {}
            Edit::DisableRevokedTrack => return false,
            Edit::Remove(id) if !self.remove(id) => return false,
            Edit::Remove(_) => {}
            Edit::Delay(ms) => self.delay_ms = ms,
        }
        if before == self.selected {
            self.invalidate_cache();
        } else {
            self.selection_changed();
        }
        true
    }

    #[cfg(test)]
    pub(super) fn apply(&mut self, command: Command) -> bool {
        self.prepare(command).is_some_and(|edit| self.commit(edit))
    }

    pub(super) fn embedded_tracks(&mut self, tracks: &[iris_mpv::Track]) {
        let tracks: Arc<[_]> = tracks.iter().map(TrackName::new).collect();
        if self.embedded != tracks {
            if let Some(id) = self.showing
                && let Some(old) = self.embedded.iter().find(|track| track.id == id)
                && !tracks.contains(old)
            {
                self.saying = None;
            }
            self.embedded = tracks;
            self.embedded_changed = true;
            self.selection_changed();
            // Keep this list's generation through selection changes. A
            // queued off/on pair still belongs to this same menu.
            self.embedded_revision = self.line_revision;
        }
        if self.tracks.is_empty() && self.embedded.is_empty() && self.delay_ms != 0 {
            self.delay_ms = 0;
            self.invalidate_cache();
        }
    }

    pub(super) fn native_active(&self) -> bool {
        self.showing.is_some()
    }

    pub(super) fn embedded_selected(&mut self, id: Option<u32>) {
        if self.showing != id {
            self.showing = id;
            self.saying = None;
            self.embedded_changed = true;
            self.selection_changed();
        }
    }

    pub(super) fn embedded_text(&mut self, text: &str) {
        let text = text.trim();
        let text = (!text.is_empty()
            && text.len() <= text::MAX_DISPLAY
            && !has_disallowed_multiline_char(text))
        .then_some(text);
        if self.saying.as_deref() != text {
            self.saying = text.map(Arc::from);
            self.embedded_changed = true;
            self.invalidate_cache();
        }
    }

    pub(super) fn take_embedded_change(&mut self) -> bool {
        std::mem::take(&mut self.embedded_changed)
    }

    fn admit(&self, track: &SubtitleTrack) -> Option<u32> {
        let id = self.last_id.checked_add(1)?;
        let (bytes, cues) = self.tracks.iter().fold((0usize, 0usize), |(b, c), (_, t)| {
            (b.saturating_add(t.bytes), c.saturating_add(t.cue_count()))
        });
        if self.tracks.len() >= MAX_TRACKS
            || bytes.saturating_add(track.bytes) > MAX_SUBTITLE_BYTES
            || cues.saturating_add(track.cue_count()) > text::MAX_CUES
            || (track.plain.is_some() && !self.tags.audio)
        {
            return None;
        }
        Some(id)
    }

    fn insert(&mut self, track: SubtitleTrack) -> Option<u32> {
        let id = self.admit(&track)?;
        self.last_id = id;
        self.tracks.push((id, track));
        self.invalidate_cache();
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
        self.invalidate_cache();
        true
    }

    fn selection(&self, slot: SubtitleSlot, id: Option<u32>) -> [Option<u32>; 2] {
        let i = usize::from(matches!(slot, Secondary));
        let mut selected = self.selected;
        if id.is_some() && id == selected[1 - i] {
            selected.swap(0, 1);
        } else {
            selected[i] = id;
        }
        selected
    }

    fn display_time(&self, start: i64) -> Duration {
        Duration::from_millis(
            u64::try_from(start.saturating_add(i64::from(self.delay_ms))).unwrap_or(0),
        )
    }

    pub(super) fn snapshot(&self, position: Duration) -> SubtitleSnapshot {
        if self.tracks.is_empty()
            && self.embedded.is_empty()
            && !self.tags.audio
            && self.delay_ms == 0
        {
            return SubtitleSnapshot::default();
        }
        if let Some(hit) = self.cache.borrow().as_ref()
            && position >= hit.from
            && position < hit.until
        {
            return hit.snapshot.clone();
        }

        let embedded_selected = self
            .showing
            .filter(|id| self.selected[0].is_none() && self.embedded.iter().any(|t| t.id == *id));
        let tracks: Vec<u32> = self.tracks.iter().map(|&(id, _)| id).collect();
        if self.selected == [None, None] {
            let snapshot = SubtitleSnapshot {
                tracks,
                embedded: Arc::clone(&self.embedded),
                embedded_revision: self.embedded_revision,
                embedded_selected,
                embedded_text: embedded_selected.and(self.saying.clone()),
                line_revision: embedded_selected.map_or(0, |_| self.line_revision),
                selected: self.selected,
                delay_ms: self.delay_ms,
                song: self.song([None, None], &[], None, None, None),
                ..SubtitleSnapshot::default()
            };
            *self.cache.borrow_mut() = Some(CachedSnapshot {
                from: Duration::ZERO,
                until: Duration::MAX,
                snapshot: snapshot.clone(),
            });
            return snapshot;
        }

        let delay = i64::from(self.delay_ms);
        let origin = -delay;
        let clock = i64::try_from(position.as_millis())
            .ok()
            .and_then(|ms| ms.checked_add(origin));
        let [primary, secondary] = self.selected.map(|id| {
            let id = id?;
            self.tracks.iter().find(|(k, _)| *k == id).map(|(_, t)| t)
        });
        let primary_timed = primary.filter(|t| t.plain.is_none());
        let secondary_timed = secondary.filter(|t| t.plain.is_none());
        let (reference, ref_is_primary) = match primary_timed {
            Some(t) => (Some(t), true),
            None => (secondary_timed, false),
        };
        let starts = reference.map_or(&[][..], |t| t.starts.as_slice());
        let skipped = if starts.first().is_none_or(|&t| t >= origin) {
            0
        } else {
            starts.partition_point(|&t| t < origin)
        };
        let starts = &starts[skipped..];
        let clipped = reference
            .filter(|_| skipped != 0)
            .and_then(|t| t.seek_point_index(origin, origin).map(|p| p.0))
            .filter(|&t| t < origin);
        let point_with_idx = reference.and_then(|t| t.seek_point_index(clock?, origin));
        let point = point_with_idx.map(|(at, restored, _)| (at, restored));
        let current = point.map(|p| p.0);
        let display_time = |&s: &i64| self.display_time(s);
        let before_pos = starts.partition_point(|s| display_time(s) < position);
        let mut before = before_pos;
        if let Some(active) = current
            && starts[..before].last() == Some(&active)
        {
            let at = display_time(&active);
            while before > 0 && display_time(&starts[before - 1]) >= at {
                before -= 1;
            }
        }
        let exact_start_hit = starts.get(before_pos).map(display_time) == Some(position);
        let after = if starts
            .get(before_pos)
            .is_none_or(|s| display_time(s) > position)
        {
            before_pos
        } else {
            before_pos
                + 1
                + starts[before_pos + 1..].partition_point(|s| display_time(s) <= position)
        };
        let ref_text = reference
            .zip(point_with_idx)
            .map(|(t, (_, _, idx))| t.cue_text(idx));
        let (primary_text, secondary_text) = if ref_is_primary {
            (ref_text, secondary.and_then(|t| t.at(clock?)))
        } else {
            (primary.and_then(|t| t.at(clock?)), ref_text)
        };
        let snapshot = SubtitleSnapshot {
            tracks,
            embedded: Arc::clone(&self.embedded),
            embedded_revision: self.embedded_revision,
            embedded_selected,
            embedded_text: embedded_selected.and(self.saying.clone()),
            selected: self.selected,
            delay_ms: self.delay_ms,
            line_revision: self.line_revision,
            previous: before
                .checked_sub(1)
                .map(|i| display_time(&starts[i]))
                .or_else(|| {
                    clipped
                        .filter(|&t| !position.is_zero() && Some(t) != current)
                        .map(|_| Duration::ZERO)
                })
                .filter(|_| embedded_selected.is_none()),
            next: starts
                .get(after)
                .map(display_time)
                .filter(|_| embedded_selected.is_none()),
            primary: primary_text,
            secondary: secondary_text,
            song: self.song([primary, secondary], starts, clipped, clock, point),
        };

        if let Some(clk) = clock {
            let (from, until) = if position.is_zero() || exact_start_hit {
                (position, position.saturating_add(Duration::from_nanos(1)))
            } else {
                let mut from = Duration::from_nanos(1);
                let mut until = Duration::MAX;
                if let Some(prev_s) = before_pos.checked_sub(1) {
                    from = from
                        .max(display_time(&starts[prev_s]).saturating_add(Duration::from_nanos(1)));
                }
                if let Some(next_s) = starts.get(before_pos) {
                    until = until.min(display_time(next_s));
                }
                for t in [primary_timed, secondary_timed].into_iter().flatten() {
                    let (cur, next) = t.state_window(clk);
                    if let Some((since, _)) = cur {
                        from = from.max(self.display_time(since));
                    }
                    if let Some(next_at) = next
                        && let Ok(ms) = u64::try_from(next_at.saturating_add(delay))
                    {
                        until = until.min(Duration::from_millis(ms));
                    }
                }
                (from, until)
            };
            if position >= from && position < until {
                *self.cache.borrow_mut() = Some(CachedSnapshot {
                    from,
                    until,
                    snapshot: snapshot.clone(),
                });
            }
        }
        snapshot
    }
}

#[cfg(test)]
pub(in crate::worker) mod playback_test;
#[cfg(test)]
mod tests;
