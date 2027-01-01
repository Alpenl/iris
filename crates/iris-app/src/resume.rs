//! One coordinator across all windows viewing a media revision in a profile session.
mod markers;
use crate::{Action, LoadId, OpenRequest, Phase, PlaybackMode, Player, State};
use iris_core::{
    ProfileMode,
    history::{MAX_PROGRESS_CHOICES, decode_progress, encode_progress},
};
pub use iris_core::{
    annotations::References,
    history::{
        ColorLabel, FolderSkip, PointLink, Progress, TimeLink, Watched, clock, progress_key,
    },
    library::{ContentId, ContentRevision, MediaKey, ProfileId},
};
pub use markers::{Markers, TimeMarker};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Rebuild from live grants before each callback, including the final save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub mode: ProfileMode,
    pub session: u64,
    pub media: MediaKey,
    pub load: LoadId,
}

impl Target {
    fn active(self, player: &Player) -> bool {
        self.mode == ProfileMode::Normal && self.session != 0 && player.is_current(self.load)
    }

    fn duration(self, player: &Player) -> Option<Duration> {
        let s = player.state();
        (self.active(player) && !s.still_image)
            .then_some(s.duration)
            .flatten()
    }

    /// User annotations have a separate collection and revision from history.
    pub fn marker_key(self, player: &Player) -> Option<String> {
        self.duration(player).map(|_| TimeMarker::key(self.media))
    }

    /// Revalidate the exact revision on the profile writer before reading
    /// annotations or committing a change. A library path is never a grant.
    pub fn marker_digest(self, entry: &iris_core::library::Entry) -> Option<String> {
        let iris_core::library::Location::Local(file) = &entry.location else {
            return None;
        };
        (self.mode == ProfileMode::Normal
            && self.session != 0
            && entry.key == self.media
            && entry.available)
            .then(|| iris_base::text::hex_encode(&file.digest))
    }

    /// Use the confirmed frame time even at EOF, where the visible seek bar
    /// may already show the full duration.
    pub fn add_marker(
        self,
        player: &Player,
        digest: &str,
        markers: &mut Markers,
        id: String,
        label: String,
        color: Option<ColorLabel>,
    ) -> bool {
        self.duration(player)
            .is_some_and(|d| markers.matches(self.media, digest, d))
            && u64::try_from(player.state().position.as_millis()).is_ok_and(|position_ms| {
                markers.insert(TimeMarker {
                    id,
                    position_ms,
                    label,
                    color,
                })
            })
    }

    /// None as input means a verified absent key, never a failed read.
    pub fn markers(self, player: &Player, digest: &str, value: Option<&[u8]>) -> Option<Markers> {
        let mut markers = Markers::new(self.media, digest, self.duration(player)?)?;
        let Some(value) = value else {
            return Some(markers);
        };
        let mut data = value.strip_prefix(&[1])?.strip_prefix(digest.as_bytes())?;
        let count = usize::from(u16::from_le_bytes(read(&mut data)?));
        if count > Markers::LIMIT {
            return None;
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let position_ms = u64::from_le_bytes(read(&mut data)?);
            let mut text = || {
                let n = usize::from(u16::from_le_bytes(read(&mut data)?));
                std::str::from_utf8(data.split_off(..n)?).ok()
            };
            let (id, label) = (text()?.to_owned(), text()?.to_owned());
            let color = match text()? {
                "" => None,
                name => Some(ColorLabel::parse(name)?),
            };
            items.push(TimeMarker {
                id,
                position_ms,
                label,
                color,
            });
        }
        (data.is_empty() && markers.restore_batch(items)).then_some(markers)
    }

    pub fn encode_markers(
        self,
        player: &Player,
        digest: &str,
        markers: &Markers,
    ) -> Option<Vec<u8>> {
        markers
            .matches(self.media, digest, self.duration(player)?)
            .then(|| TimeMarker::encode(digest, markers.items()))
            .flatten()
    }
}

/// Only explicitly selected transport operations take ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Play,
    Pause,
    Seek,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    target: Target,
    generation: u64,
    order: u64,
}

/// A bounded write captured on the player thread. A subsequent successful
/// control revokes pending jobs before they enter the profile writer.
pub struct Save {
    owner: Owner,
    authority: Arc<AtomicU64>,
    key: String,
    revision: Option<u64>,
    value: Vec<u8>,
}

impl Save {
    pub fn current(&self) -> bool {
        self.authority.load(Ordering::Acquire) == self.owner.order
    }

    pub fn write<E>(
        &self,
        commit: impl FnOnce(u64, &str, Option<u64>, &[u8]) -> Result<u64, E>,
    ) -> Result<Option<u64>, E> {
        if !self.current() {
            return Ok(None);
        }
        commit(
            self.owner.target.session,
            &self.key,
            self.revision,
            &self.value,
        )
        .map(Some)
    }
}

/// Issued in user order. Drop if dispatch or execution fails.
pub struct Intent {
    owner: Owner,
    control: Option<Control>,
    rule: FolderSkip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Playback,
    /// Drag, buffer, seek, stepping, discontinuity or other unverified time.
    Interrupted,
    /// A confirmed automatic seek landing, never the requested timestamp.
    Settled,
    /// Active A/B repetition. The player's file loop is also checked directly.
    Looping,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RestoreError<E> {
    Inactive,
    Read(E),
    Invalid,
}

#[derive(Default)]
struct Clock {
    rule: FolderSkip,
    opening: bool,
    awaiting_seek: bool,
    outro_sent: bool,
    previous: Option<(Instant, State)>,
}

#[derive(Clone, Copy)]
enum Tick {
    Seek(Duration),
    Played(Duration, Option<Duration>),
    Ended,
}

impl Tick {
    fn action(self) -> Option<Action> {
        match self {
            Self::Seek(to) | Self::Played(_, Some(to)) => Some(Action::Seek(to)),
            Self::Played(_, None) | Self::Ended => None,
        }
    }
}

impl Clock {
    fn advance(
        &mut self,
        player: &Player,
        activity: Activity,
        now: Instant,
        saved: Option<Duration>,
    ) -> Option<Tick> {
        let state = player.state();
        let prior = self.previous.take();
        if activity == Activity::Interrupted || state.still_image {
            return None;
        }
        let duration = state.duration?;
        let looping = activity == Activity::Looping || player.playback_mode() == PlaybackMode::Loop;
        if looping {
            self.opening = false;
        }
        if state.ended {
            self.awaiting_seek = false;
            return (!looping).then_some(Tick::Ended);
        }
        if activity == Activity::Settled {
            self.awaiting_seek = false;
            return None;
        }
        if state.paused
            || self.awaiting_seek
            || (self.opening && self.rule != FolderSkip::default() && !state.can_step_frames)
        {
            return None;
        }
        let rule = if state.can_step_frames {
            self.rule
        } else {
            FolderSkip::default()
        };
        if std::mem::take(&mut self.opening)
            && let Some(position) = rule.opening_target(state.position, duration, saved)
        {
            self.awaiting_seek = true;
            return Some(Tick::Seek(position));
        }
        if prior.is_some_and(|(at, _)| now <= at) {
            return None;
        }
        self.previous = Some((now, state));
        let (at, before) = prior?;
        if !continuous(before, state, now.checked_duration_since(at)?) {
            return None;
        }
        if !looping
            && !self.outro_sent
            && state.position < duration
            && rule
                .outro(duration)
                .is_some_and(|end| before.position < end && end <= state.position)
        {
            self.outro_sent = true;
            self.awaiting_seek = true;
            self.previous = None;
            return Some(Tick::Played(before.position, Some(duration)));
        }
        Some(Tick::Played(before.position, None))
    }
}

/// The same automatic cuts for local opens without a progress owner. This
/// clock has no MediaKey, write authority or intent order. Only a verified
/// automatic queue advance can lend a read-only hint for the intro.
pub struct FolderClock {
    load: LoadId,
    clock: Clock,
    saved: Option<(Duration, Duration)>,
}

impl FolderClock {
    pub fn open(
        player: &Player,
        mode: ProfileMode,
        request: &OpenRequest,
        rule: FolderSkip,
    ) -> Option<Self> {
        (mode == ProfileMode::Normal
            && player.phase() == Phase::Opening
            && player.is_current(request.id())
            && local_parent(request).is_some())
        .then(|| Self {
            load: request.id(),
            saved: None,
            clock: Clock {
                rule,
                opening: true,
                ..Clock::default()
            },
        })
    }

    pub fn update_folder(&mut self, rule: FolderSkip) {
        self.clock.rule = rule;
    }

    pub fn protect_opening(&mut self, player: &Player, target: Target, resume: &Resume) {
        if player.phase() == Phase::Opening
            && target.load == self.load
            && resume.accepts(player, target)
        {
            match resume.candidates() {
                [one] => self.saved = Some((one.position, one.duration)),
                [] => {}
                _ => self.clock.opening = false,
            }
        }
    }

    /// Only an accepted transport command should cancel the opening.
    pub fn interrupt(&mut self) {
        self.clock.opening = false;
        self.clock.awaiting_seek = false;
        self.clock.previous = None;
    }

    pub fn observe(&mut self, player: &Player, activity: Activity, now: Instant) -> Option<Action> {
        if !player.is_current(self.load) {
            return None;
        }
        let state = player.state();
        let saved = self
            .saved
            .filter(|(_, duration)| {
                state.can_step_frames
                    && state.duration == Some(*duration)
                    && self
                        .clock
                        .rule
                        .opening_target(Duration::ZERO, *duration, None)
                        .is_some()
            })
            .map(|(position, _)| position);
        self.clock.advance(player, activity, now, saved)?.action()
    }
}

/// Called with an already authorized local file, never a source URL or a
/// user-supplied folder search. In particular, do not walk up ancestors.
pub fn local_parent(request: &OpenRequest) -> Option<&Path> {
    request.path().parent().filter(|p| {
        p.is_absolute() && !p.components().any(|c| c == std::path::Component::ParentDir)
    })
}

/// A clear also covers opens still waiting on file or playlist authorization.
/// The profile writer advances its cutoff only after a successful deletion.
#[derive(Clone, Default)]
pub struct HistoryCutoff(Arc<AtomicU64>);

#[derive(Clone)]
pub struct Recording {
    cutoff: HistoryCutoff,
    order: u64,
}

impl HistoryCutoff {
    pub fn clear(&self) {
        let order = crate::playback_order().unwrap_or(u64::MAX);
        self.0.fetch_max(order, Ordering::AcqRel);
    }

    pub fn recording(&self, request: &OpenRequest) -> Option<Recording> {
        let recording = Recording {
            cutoff: self.clone(),
            order: request.order,
        };
        recording.current().then_some(recording)
    }
}

impl Recording {
    pub fn current(&self) -> bool {
        self.order > self.cutoff.0.load(Ordering::Acquire)
    }
}

/// Session-local order of successful controls. A pending file check may
/// outlive every window currently holding the row. Only an ordinal per
/// played revision survives closing the last window, never a path or clock.
#[derive(Default, Clone)]
pub struct IntentHistory(Rc<RefCell<BTreeMap<MediaKey, u64>>>);

impl IntentHistory {
    /// Follow a verified index publication even when the row was already
    /// released. A file lookup begun earlier may still be in flight.
    pub fn bind_indexed(&self, loose: MediaKey, media: MediaKey) -> bool {
        if !loose.is_loose() || media.is_loose() || media.profile != loose.profile {
            return false;
        }
        let mut history = self.0.borrow_mut();
        if let Some(order) = history.get(&loose).copied() {
            let latest = history.entry(media).or_default();
            *latest = (*latest).max(order);
        }
        true
    }
}

pub struct Resume {
    intents: IntentHistory,
    session: u64,
    generation: u64,
    media: MediaKey,
    indexed: Option<MediaKey>,
    key: String,
    loaded: bool,
    revision: Option<u64>,
    candidates: Vec<Progress>,
    dirty: bool,
    owner: Option<Owner>,
    authority: Arc<AtomicU64>,
    clock: Clock,
}

impl Drop for Resume {
    fn drop(&mut self) {
        self.authority.store(0, Ordering::Release);
    }
}

impl Resume {
    pub fn open<E>(
        player: &Player,
        target: Target,
        read: impl FnOnce(&str) -> Result<Option<(u64, Vec<u8>)>, E>,
    ) -> Result<Self, RestoreError<E>> {
        let mut resume = Self::pending(player, target, IntentHistory::default())
            .ok_or(RestoreError::Inactive)?;
        let rec = read(&resume.key).map_err(RestoreError::Read)?;
        resume
            .restore(rec)
            .then_some(resume)
            .ok_or(RestoreError::Invalid)
    }

    /// Reserve user intent order while another thread reads the profile.
    pub fn pending(player: &Player, target: Target, intents: IntentHistory) -> Option<Self> {
        target
            .active(player)
            .then(crate::playback_order)
            .flatten()
            .map(|generation| Self {
                intents,
                session: target.session,
                generation,
                media: target.media,
                indexed: None,
                key: progress_key(target.media),
                loaded: false,
                revision: None,
                candidates: vec![],
                dirty: false,
                owner: None,
                authority: Arc::new(AtomicU64::new(0)),
                clock: Clock::default(),
            })
    }

    pub fn pending_key(&self) -> Option<&str> {
        (!self.loaded).then_some(self.key.as_str())
    }

    pub fn restore(&mut self, record: Option<(u64, Vec<u8>)>) -> bool {
        if self.loaded {
            return false;
        }
        if let Some((revision, value)) = record {
            let Some(candidates) = (revision != 0).then(|| decode_progress(&value)).flatten()
            else {
                return false;
            };
            self.revision = Some(revision);
            self.candidates = candidates;
        }
        self.loaded = true;
        true
    }

    pub fn preferred(&self) -> Option<Progress> {
        match &self.candidates[..] {
            [one] => Some(*one),
            _ => None,
        }
    }

    pub fn candidates(&self) -> &[Progress] {
        &self.candidates
    }

    /// An authorized scan bound this still-playing file to an indexed cut.
    /// Keep the original load and the new one on the same clock and writer.
    pub fn bind_indexed(&mut self, media: MediaKey) -> bool {
        if self.indexed.is_some_and(|existing| existing != media)
            || !self.intents.bind_indexed(self.media, media)
        {
            return false;
        }
        self.indexed = Some(media);
        true
    }

    fn accepts(&self, player: &Player, target: Target) -> bool {
        self.session == target.session
            && (self.media == target.media || self.indexed == Some(target.media))
            && target.active(player)
    }

    fn owns(&self, player: &Player, target: Target, owner: Owner) -> bool {
        target == owner.target && self.owner == Some(owner) && self.accepts(player, target)
    }

    fn issue(
        &self,
        target: Target,
        control: Option<Control>,
        rule: FolderSkip,
        order: u64,
    ) -> Intent {
        Intent {
            owner: Owner {
                target,
                generation: self.generation,
                order,
            },
            control,
            rule,
        }
    }

    /// Capture only a user-selected open. The adapter supplies a rule solely
    /// for a seekable local video with permission to use this exact folder.
    pub fn opening(
        &self,
        player: &Player,
        target: Target,
        request: &OpenRequest,
        lookup: impl FnOnce(&Path) -> Option<FolderSkip>,
    ) -> Option<Intent> {
        if !self.accepts(player, target)
            || request.id() != target.load
            || player.phase() != Phase::Opening
        {
            return None;
        }
        let rule = local_parent(request).and_then(lookup).unwrap_or_default();
        Some(self.issue(target, None, rule, request.order))
    }

    pub fn control(&mut self, player: &Player, target: Target, control: Control) -> Option<Intent> {
        if !self.accepts(player, target) || player.state().still_image {
            return None;
        }
        let rule = if self.owner.is_some_and(|o| o.target == target) {
            self.clock.previous = None;
            self.clock.rule
        } else {
            FolderSkip::default()
        };
        Some(self.issue(target, Some(control), rule, crate::playback_order()?))
    }

    /// Call only for a successful user operation after Player::observe, never
    /// for optimistic dispatch. A late acknowledgement cannot reclaim ownership.
    pub fn confirm(&mut self, player: &Player, target: Target, intent: Intent) -> Option<Owner> {
        let owner = intent.owner;
        let state = player.state();
        if !self.loaded
            || owner.target != target
            || self.generation != owner.generation
            || !self.accepts(player, target)
            || !matches!(
                player.phase(),
                Phase::Playing | Phase::Paused | Phase::Ended
            )
            || state.still_image
            || state.duration.is_none()
            || matches!(intent.control, Some(Control::Play) if state.paused || state.ended)
            || matches!(intent.control, Some(Control::Pause) if !state.paused)
        {
            return None;
        }
        let mut intents = self.intents.0.borrow_mut();
        let last = intents
            .entry(self.indexed.unwrap_or(self.media))
            .or_default();
        if *last >= owner.order {
            return None;
        }
        *last = owner.order;
        drop(intents);
        let same_load = self.owner.is_some_and(|o| o.target == target);
        self.clock = Clock {
            opening: intent.control.is_none(),
            rule: intent.rule,
            outro_sent: same_load && self.clock.outro_sent,
            ..Clock::default()
        };
        self.authority.store(owner.order, Ordering::Release);
        self.owner = Some(owner);
        if intent.control.is_some() {
            self.record(state, None);
        }
        Some(owner)
    }

    fn record(&mut self, state: State, played_from: Option<Duration>) {
        let Some(duration) = state.duration.filter(|_| self.candidates.len() <= 1) else {
            return;
        };
        let previous = self.preferred().filter(|p| p.duration == duration);
        let mut watched = previous.map(|p| p.watched).unwrap_or_default();
        let mut position = state.timeline_position();
        if let Some(start) = played_from {
            watched.mark(start, state.position, duration);
            // A failed automatic seek or a loop may still produce real frames.
            // Only a confirmed user operation can move an effective point back.
            if let Some(saved) = previous.filter(|p| p.effective() && p.position > position) {
                position = saved.position;
            }
        }
        let next = Progress {
            position,
            duration,
            watched,
        };
        if previous != Some(next) {
            self.candidates.clear();
            self.candidates.push(next);
            self.dirty = true;
        }
    }

    /// Invoke after a fresh, accepted player observation. Dispatch returned
    /// automatic seeks through Player::submit. Only the engine reports EOF.
    pub fn observe(
        &mut self,
        player: &Player,
        target: Target,
        owner: Owner,
        activity: Activity,
        now: Instant,
    ) -> Option<Action> {
        if !self.owns(player, target, owner) || self.candidates.len() > 1 {
            return None;
        }
        let state = player.state();
        let saved = self
            .preferred()
            .filter(|p| Some(p.duration) == state.duration)
            .map(|p| p.position);
        let tick = self.clock.advance(player, activity, now, saved)?;
        match tick {
            Tick::Played(from, _) => self.record(state, Some(from)),
            Tick::Ended => self.record(state, None),
            Tick::Seek(_) => {}
        }
        tick.action()
    }

    /// A confirmed edit from another window can change an upcoming outro,
    /// but can never restart the one-shot opening or claim this user's clock.
    pub fn update_folder(
        &mut self,
        player: &Player,
        target: Target,
        owner: Owner,
        rule: FolderSkip,
    ) {
        if self.owns(player, target, owner) {
            self.clock.rule = rule;
        }
    }

    /// On backend rejection let normal playback continue without retrying.
    pub fn rejected(&mut self, player: &Player, target: Target, owner: Owner) {
        if self.owns(player, target, owner) {
            self.clock.awaiting_seek = false;
            self.clock.previous = None;
        }
    }

    /// Reconcile a compare-and-swap conflict against the latest record of
    /// this key. Distinct positions remain choices even if one is further on.
    pub fn merge_unordered(
        &mut self,
        player: &Player,
        target: Target,
        owner: Owner,
        revision: u64,
        value: &[u8],
    ) -> bool {
        self.owns(player, target, owner) && self.merge(revision, value)
    }

    pub fn merge_conflict(&mut self, save: &Save, revision: u64, value: &[u8]) -> bool {
        save.current()
            && self.owner == Some(save.owner)
            && self.revision == save.revision
            && self.merge(revision, value)
    }

    fn merge(&mut self, revision: u64, value: &[u8]) -> bool {
        let Some(remote) = (revision > self.revision.unwrap_or(0))
            .then(|| decode_progress(value))
            .flatten()
        else {
            return false;
        };
        let mut merged = self.candidates.clone();
        for item in remote {
            if let Some(p) = merged
                .iter_mut()
                .find(|p| p.position == item.position && p.duration == item.duration)
            {
                p.watched.union(item.watched);
            } else if merged.len() < MAX_PROGRESS_CHOICES {
                merged.push(item);
            } else {
                return false;
            }
        }
        self.candidates = merged;
        self.revision = Some(revision);
        self.dirty = true;
        self.clock.previous = None;
        true
    }

    /// Confirm a successful user seek to a selected candidate. Preserve
    /// coverage from the same timeline and record the actual landing.
    pub fn resolve(
        &mut self,
        player: &Player,
        target: Target,
        intent: Intent,
        selected: Progress,
    ) -> Option<Owner> {
        if intent.control != Some(Control::Seek)
            || !self.candidates.contains(&selected)
            || player.state().duration != Some(selected.duration)
            || self.candidates.len() < 2
        {
            return None;
        }
        let owner = self.confirm(player, target, intent)?;
        let mut chosen = selected;
        for other in &self.candidates {
            if other.duration == chosen.duration {
                chosen.watched.union(other.watched);
            }
        }
        self.candidates.clear();
        self.candidates.push(chosen);
        self.dirty = true;
        self.record(player.state(), None);
        Some(owner)
    }

    /// Capture before revoking a load. The detached save contains confirmed
    /// progress only, no player or filesystem handles.
    pub fn prepare_save(&self, player: &Player, target: Target, owner: Owner) -> Option<Save> {
        if !self.owns(player, target, owner) || !self.dirty {
            return None;
        }
        Some(Save {
            owner,
            authority: Arc::clone(&self.authority),
            key: self.key.clone(),
            revision: self.revision,
            value: encode_progress(&self.candidates)?,
        })
    }

    /// Rebase a queued save after the previous transaction has completed.
    /// Never put an older snapshot back over newer observations.
    pub fn refresh_save(&self, save: &mut Save) -> bool {
        if !save.current() || self.owner != Some(save.owner) || !self.dirty {
            return false;
        }
        let Some(value) = encode_progress(&self.candidates) else {
            return false;
        };
        save.revision = self.revision;
        save.value = value;
        true
    }

    /// The writer may finish while the owner changes. Advance the CAS token
    /// in that case, but never clear a newer uncommitted edit.
    pub fn committed(&mut self, save: &Save, revision: u64) -> bool {
        if self.generation != save.owner.generation
            || self.revision != save.revision
            || revision <= self.revision.unwrap_or(0)
        {
            return false;
        }
        self.revision = Some(revision);
        self.dirty = encode_progress(&self.candidates).as_ref() != Some(&save.value);
        true
    }

    /// Synchronous adapter for a caller already on the profile writer.
    pub fn flush<E>(
        &mut self,
        player: &Player,
        target: Target,
        owner: Owner,
        commit: impl FnOnce(u64, &str, Option<u64>, &[u8]) -> Result<u64, E>,
    ) -> Result<bool, E> {
        let Some(save) = self.prepare_save(player, target, owner) else {
            return Ok(false);
        };
        Ok(save
            .write(commit)?
            .is_some_and(|rev| self.committed(&save, rev)))
    }
}

/// The single saved position in a raw progress record, for a list or card.
pub fn saved(record: &[u8]) -> Option<Progress> {
    match &decode_progress(record)?[..] {
        [one] => Some(*one),
        _ => None,
    }
}

fn read<const N: usize>(data: &mut &[u8]) -> Option<[u8; N]> {
    let (field, rest) = data.split_first_chunk()?;
    *data = rest;
    Some(*field)
}

fn continuous(previous: State, state: State, elapsed: Duration) -> bool {
    if previous.duration != state.duration
        || previous.speed_percent != state.speed_percent
        || state.speed_percent == 0
        || elapsed.is_zero()
        || elapsed > Duration::from_secs(2)
    {
        return false;
    }
    let speed = f64::from(state.speed_percent) / 100.0;
    let delta = state
        .position
        .saturating_sub(previous.position)
        .as_secs_f64();
    // Allow a decoder timestamp quantum but never join separate observation runs.
    delta > 0.0 && delta <= (elapsed.as_secs_f64() * speed + 0.1).min(1.5 * speed.max(1.0))
}

#[cfg(test)]
#[path = "resume/tests.rs"]
mod tests;
