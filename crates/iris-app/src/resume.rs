//! One coordinator across all windows viewing a media revision in a profile session.
mod markers;
use crate::{Action, LoadId, OpenRequest, Phase, PlaybackMode, Player, State};
use iris_core::ProfileMode;
pub use iris_core::{
    annotations::References,
    history::{ColorLabel, FolderSkip, Progress, TimeLink, Watched},
    library::{ContentId, ContentRevision, MediaKey, ProfileId},
};
pub use markers::{Markers, TimeMarker};
use std::{
    path::Path,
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

    fn key(self, prefix: &str) -> String {
        let media = self.media;
        format!(
            "{prefix}/{}/{}/{}",
            media.profile.0, media.content.0, media.revision.0
        )
    }

    fn duration(self, player: &Player) -> Option<Duration> {
        let state = player.state();
        if !self.active(player) || state.still_image {
            return None;
        }
        state.duration
    }

    /// User annotations have a separate collection and revision from history.
    pub fn marker_key(self, player: &Player) -> Option<String> {
        self.duration(player)?;
        Some(self.key("markers"))
    }

    /// Revalidate the exact revision on the profile writer before reading
    /// annotations or committing a change. A library path is never a grant.
    pub fn marker_digest(self, entry: &iris_core::library::Entry) -> Option<String> {
        use iris_core::library::Location;
        use std::fmt::Write as _;
        if self.mode != ProfileMode::Normal
            || self.session == 0
            || entry.key != self.media
            || !entry.available
        {
            return None;
        }
        let Location::Local(file) = &entry.location else {
            return None;
        };
        let mut digest = String::with_capacity(64);
        for byte in file.digest {
            write!(digest, "{byte:02x}").ok()?;
        }
        Some(digest)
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
        if !self
            .duration(player)
            .is_some_and(|d| markers.matches(self.media, digest, d))
        {
            return false;
        }
        let Ok(position_ms) = u64::try_from(player.state().position.as_millis()) else {
            return false;
        };
        markers.insert(TimeMarker {
            id,
            position_ms,
            label,
            color,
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
        for _ in 0..count {
            let position_ms = u64::from_le_bytes(read(&mut data)?);
            let mut text = || {
                let size = usize::from(u16::from_le_bytes(read(&mut data)?));
                let bytes = data.split_off(..size)?;
                std::str::from_utf8(bytes).ok()
            };
            let id = text()?.to_owned();
            let label = text()?.to_owned();
            let color = match text()? {
                "" => None,
                name => Some(ColorLabel::parse(name)?),
            };
            if !markers.insert(TimeMarker {
                id,
                position_ms,
                label,
                color,
            }) {
                return None;
            }
        }
        data.is_empty().then_some(markers)
    }

    pub fn encode_markers(
        self,
        player: &Player,
        digest: &str,
        markers: &Markers,
    ) -> Option<Vec<u8>> {
        if !markers.matches(self.media, digest, self.duration(player)?) {
            return None;
        }
        let mut bytes = vec![1];
        bytes.extend(digest.as_bytes());
        bytes.extend(u16::try_from(markers.items().len()).ok()?.to_le_bytes());
        for marker in markers.items() {
            bytes.extend(marker.position_ms.to_le_bytes());
            let color = marker.color.map(ColorLabel::as_str).unwrap_or_default();
            for field in [marker.id.as_str(), marker.label.as_str(), color] {
                bytes.extend(u16::try_from(field.len()).ok()?.to_le_bytes());
                bytes.extend(field.as_bytes());
            }
        }
        Some(bytes)
    }
}

/// Only explicitly selected transport operations take ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Play,
    Pause,
    Seek,
}

fn sequence() -> Option<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .ok()
}

/// Reserve the order of a user's open before looking up the content identity.
/// A slow fingerprint must not outrank a newer play or seek in another window.
pub struct OpenChoice {
    load: LoadId,
    order: u64,
}

impl OpenChoice {
    pub fn capture(request: &OpenRequest) -> Option<Self> {
        Some(Self {
            load: request.id(),
            order: sequence()?,
        })
    }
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
            if !looping {
                return Some(Tick::Ended);
            }
            return None;
        }
        if activity == Activity::Settled {
            self.awaiting_seek = false;
            return None;
        }
        if state.paused || self.awaiting_seek {
            return None;
        }
        if self.opening && self.rule != FolderSkip::default() && !state.can_step_frames {
            // An audio clock may arrive before the first decoded video frame.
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
        if mode != ProfileMode::Normal
            || player.phase() != Phase::Opening
            || !player.is_current(request.id())
            || local_parent(request).is_none()
        {
            return None;
        }
        Some(Self {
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

pub struct Resume {
    session: u64,
    generation: u64,
    media: MediaKey,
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
    /// The adapter supplies a read of Collection::Progress. Do not treat a
    /// corrupt or unavailable record as a new key.
    pub fn open<E>(
        player: &Player,
        target: Target,
        read: impl FnOnce(&str) -> Result<Option<(u64, Vec<u8>)>, E>,
    ) -> Result<Self, RestoreError<E>> {
        let mut resume = Self::pending(player, target).ok_or(RestoreError::Inactive)?;
        let record = read(&resume.key).map_err(RestoreError::Read)?;
        if !resume.restore(record) {
            return Err(RestoreError::Invalid);
        }
        Ok(resume)
    }

    /// Reserve user intent order while another thread reads the profile.
    /// No control can take effect until restore has accepted the record.
    pub fn pending(player: &Player, target: Target) -> Option<Self> {
        if !target.active(player) {
            return None;
        }
        // A profile may disable and re-enable history while a load remains
        // live. Neither outstanding intents nor old save handles may survive.
        let generation = sequence()?;
        let media = target.media;
        let key = target.key("progress");
        Some(Self {
            session: target.session,
            generation,
            media,
            key,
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
            let Some(candidates) = decode(&value) else {
                return false;
            };
            if revision == 0 {
                return false;
            }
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

    fn accepts(&self, player: &Player, target: Target) -> bool {
        self.session == target.session && self.media == target.media && target.active(player)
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
        &mut self,
        player: &Player,
        target: Target,
        request: &OpenRequest,
        lookup: impl FnOnce(&Path) -> Option<FolderSkip>,
    ) -> Option<Intent> {
        self.open_selected(
            player,
            target,
            request,
            OpenChoice::capture(request)?,
            lookup,
        )
    }

    pub fn open_selected(
        &self,
        player: &Player,
        target: Target,
        request: &OpenRequest,
        choice: OpenChoice,
        lookup: impl FnOnce(&Path) -> Option<FolderSkip>,
    ) -> Option<Intent> {
        if !self.accepts(player, target)
            || request.id() != target.load
            || choice.load != target.load
            || player.phase() != Phase::Opening
        {
            return None;
        }
        let rule = local_parent(request).and_then(lookup).unwrap_or_default();
        Some(self.issue(target, None, rule, choice.order))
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
        Some(self.issue(target, Some(control), rule, sequence()?))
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
            || self
                .owner
                .is_some_and(|current| current.order >= owner.order)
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
        let Some(duration) = state.duration else {
            return;
        };
        if self.candidates.len() > 1 {
            return;
        }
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
        if revision <= self.revision.unwrap_or(0) {
            return false;
        }
        let Some(remote) = decode(value) else {
            return false;
        };
        let mut merged = self.candidates.clone();
        for item in remote {
            if let Some(p) = merged
                .iter_mut()
                .find(|p| p.position == item.position && p.duration == item.duration)
            {
                p.watched.union(item.watched);
            } else if merged.len() < MAX_CHOICES {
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
        (self.owns(player, target, owner) && self.dirty).then(|| Save {
            owner,
            authority: Arc::clone(&self.authority),
            key: self.key.clone(),
            revision: self.revision,
            value: encode(&self.candidates),
        })
    }

    /// Rebase a queued save after the previous transaction has completed.
    /// Never put an older snapshot back over newer observations.
    pub fn refresh_save(&self, save: &mut Save) -> bool {
        if !save.current() || self.owner != Some(save.owner) || !self.dirty {
            return false;
        }
        save.revision = self.revision;
        save.value = encode(&self.candidates);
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
        self.dirty = save.value != encode(&self.candidates);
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
        let Some(revision) = save.write(commit)? else {
            return Ok(false);
        };
        Ok(self.committed(&save, revision))
    }
}

// Progress v1: version byte followed by 1..64 fixed records. Each stores
// two (seconds: u64, nanoseconds: u32) pairs and 16 coverage words, all LE.
const MAX_CHOICES: usize = 64;
const RECORD_SIZE: usize = 2 * 12 + 16 * 8;

fn encode(progress: &[Progress]) -> Vec<u8> {
    let mut bytes = vec![1];
    for p in progress {
        for time in [p.position, p.duration] {
            bytes.extend(time.as_secs().to_le_bytes());
            bytes.extend(time.subsec_nanos().to_le_bytes());
        }
        for word in p.watched.words() {
            bytes.extend(word.to_le_bytes());
        }
    }
    bytes
}

fn read<const N: usize>(data: &mut &[u8]) -> Option<[u8; N]> {
    let (field, rest) = data.split_first_chunk()?;
    *data = rest;
    Some(*field)
}

fn decode(bytes: &[u8]) -> Option<Vec<Progress>> {
    let records = bytes.strip_prefix(&[1])?;
    if records.is_empty()
        || records.len() > RECORD_SIZE * MAX_CHOICES
        || !records.len().is_multiple_of(RECORD_SIZE)
    {
        return None;
    }
    records
        .as_chunks::<RECORD_SIZE>()
        .0
        .iter()
        .map(|record| {
            let mut data = record.as_slice();
            let mut time = || {
                let seconds = u64::from_le_bytes(read(&mut data)?);
                let nanos = u32::from_le_bytes(read(&mut data)?);
                (nanos < 1_000_000_000).then(|| Duration::new(seconds, nanos))
            };
            let position = time()?;
            let duration = time()?;
            let mut words = [0; 16];
            for word in &mut words {
                *word = u64::from_le_bytes(read(&mut data)?);
            }
            let progress = Progress {
                position,
                duration,
                watched: Watched::from_words(words),
            };
            progress.valid().then_some(progress)
        })
        .collect()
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
