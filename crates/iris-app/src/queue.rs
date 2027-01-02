//! One active queue and at most one staged pending queue per player.
//! Ordered rows from local gestures and from revisioned lists use the same
//! shuffle, stepping and EOF rules.
pub mod playlist;

use super::{LoadId, LocalBatch, OpenRequest, Phase, Player};
pub use iris_core::playlist::PlaybackMode;
use playlist::{Destination, InterludeStep, Playback, PlaylistRequest};
use std::{
    hash::{BuildHasher, RandomState},
    sync::{Arc, Weak},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueStep {
    Previous,
    Next,
}

pub enum QueueAction {
    Open(OpenRequest),
    Resolve(PlaylistRequest),
    Replay,
}

#[derive(Clone)]
struct Entry {
    row: usize,
    destination: Destination,
}

#[derive(Clone, Default)]
pub(super) struct QueueState {
    gesture: Weak<()>,
    entries: Vec<Entry>,
    cursor: usize,
    confirmed: Option<usize>,
    order: PlaybackMode,
    looping: bool,
    playback: Playback,
}

struct Pending {
    token: Weak<u64>,
    state: Box<QueueState>,
    insert: Option<usize>,
}

#[derive(Default)]
pub(super) struct Queue {
    active: QueueState,
    pending: Option<Pending>,
}

impl LocalBatch {
    /// Rows granted together by selecting this occurrence. Listed folders
    /// remain separate even when one gesture also granted individual files.
    pub fn queue_members(&self, row: usize) -> impl Iterator<Item = (usize, &std::path::Path)> {
        let sel = self.items().get(row).filter(|i| i.intent().can_play());
        self.items()
            .iter()
            .enumerate()
            .filter_map(move |(r, item)| {
                let (sel, path) = (sel?, item.path()?);
                (item.intent().can_play()
                    && item.listed == sel.listed
                    && (!item.listed || path.parent() == sel.path()?.parent()))
                .then_some((r, path))
            })
    }
}

impl QueueState {
    fn from_batch(batch: &LocalBatch, row: usize) -> Option<Self> {
        let selected = batch.items().get(row)?;
        let mut cursor = None;
        let entries: Vec<_> = batch
            .queue_members(row)
            .enumerate()
            .map(|(idx, (r, path))| {
                if r == row {
                    cursor = Some(idx);
                }
                Entry {
                    row: r,
                    destination: Destination::Local(path.to_owned()),
                }
            })
            .collect();
        let order = if !selected.listed && entries.len() > 1 {
            PlaybackMode::Next
        } else {
            PlaybackMode::Pause
        };
        Some(Self {
            gesture: Arc::downgrade(&batch.gesture),
            entries,
            cursor: cursor?,
            order,
            ..Self::default()
        })
    }

    pub(super) fn find_row(&self, row: usize) -> Option<usize> {
        if self.entries.get(row).is_some_and(|e| e.row == row) {
            return Some(row);
        }
        if self.order != PlaybackMode::Shuffle {
            self.entries.binary_search_by_key(&row, |e| e.row).ok()
        } else {
            self.entries.iter().position(|e| e.row == row)
        }
    }

    fn target(&self) -> Option<usize> {
        self.entries.get(self.cursor).map(|entry| entry.row)
    }

    fn playback_mode(&self) -> PlaybackMode {
        if self.looping {
            PlaybackMode::Loop
        } else {
            self.order
        }
    }

    fn set_playback_mode(&mut self, mode: PlaybackMode) {
        use PlaybackMode::*;
        if mode == Loop {
            self.looping = true;
            return;
        }
        if self.order != mode {
            if mode == Shuffle {
                self.start_shuffle();
            } else if self.order == Shuffle {
                self.restore_order();
            }
        }
        self.looping = false;
        self.order = mode;
    }

    fn start_shuffle(&mut self) {
        if self.entries.len() > 1 {
            self.entries.swap(0, self.cursor);
            self.cursor = 0;
            shuffle(&mut self.entries[1..]);
        }
    }

    fn restore_order(&mut self) {
        if let Some(row) = self.target() {
            self.entries.sort_unstable_by_key(|item| item.row);
            self.cursor = self.entries.partition_point(|item| item.row < row);
        }
    }

    fn step(&mut self, step: QueueStep) -> Option<()> {
        let len = self.entries.len();
        if len < 2 {
            return None;
        }
        let (next, wrapped) = match step {
            QueueStep::Previous if self.cursor > 0 => (self.cursor - 1, false),
            QueueStep::Next if self.cursor + 1 < len => (self.cursor + 1, false),
            QueueStep::Previous => (len - 1, true),
            QueueStep::Next => (0, true),
        };
        if wrapped && self.order == PlaybackMode::Shuffle {
            let current = self.entries[self.cursor].row;
            shuffle(&mut self.entries);
            if self.entries[next].row == current {
                self.entries.swap(next, self.cursor);
            }
        }
        self.cursor = next;
        Some(())
    }

    fn select(&mut self, cursor: usize) {
        self.playback.clear_interludes();
        // Retrying the same row changes the load, not its place in this
        // shuffle round. Otherwise already played rows can return early.
        if self.cursor != cursor {
            self.cursor = cursor;
            if self.order == PlaybackMode::Shuffle {
                self.start_shuffle();
            }
        }
    }
}

impl Queue {
    pub(super) fn waiting(&self) -> bool {
        self.live_pending().is_some()
    }

    fn live_pending(&self) -> Option<&Pending> {
        self.pending
            .as_ref()
            .filter(|pending| pending.token.strong_count() > 0)
    }

    fn live_pending_mut(&mut self) -> Option<&mut Pending> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.token.strong_count() == 0)
        {
            self.pending = None;
        }
        self.pending.as_mut()
    }

    pub(super) fn visible(&self) -> &QueueState {
        self.live_pending()
            .map_or(&self.active, |pending| &pending.state)
    }

    pub(super) fn stage(
        &mut self,
        state: QueueState,
        media: iris_core::library::MediaKey,
        insert: Option<usize>,
    ) -> Option<PlaylistRequest> {
        let token = Arc::new(crate::playback_order()?);
        self.pending = Some(Pending {
            token: Arc::downgrade(&token),
            state: Box::new(state),
            insert,
        });
        Some(PlaylistRequest::new(token, media))
    }

    pub(super) fn commit(&mut self, state: QueueState) {
        self.active = state;
        self.pending = None;
    }

    pub(super) fn confirm(&mut self) {
        // A delivery from the old media can still arrive while resolving
        // the newly selected item. It cannot confirm that pending item.
        if !self.waiting() && !self.active.playback.interrupted() {
            self.active.confirmed = self.active.target();
        }
    }
}

// A fresh keyed hash of each slot provides the draws for this permutation.
// Rows, including repeated paths, are drawn exactly once.
fn shuffle(entries: &mut [Entry]) {
    let random = RandomState::new();
    for end in (1..entries.len()).rev() {
        let pick = random.hash_one(end) as usize % (end + 1);
        entries.swap(end, pick);
    }
}

impl Player {
    pub fn open_batch(&mut self, batch: &LocalBatch, row: usize) -> Option<OpenRequest> {
        // The same gesture may also contain rows from a different directory.
        // Only an existing queue member keeps the last confirmation and mode.
        if self
            .queue
            .active
            .gesture
            .ptr_eq(&Arc::downgrade(&batch.gesture))
            && let Some(cursor) = self.queue.active.find_row(row)
        {
            let request = self.begin(self.queue.active.entries[cursor].destination.local()?)?;
            self.queue.active.select(cursor);
            self.queue.pending = None;
            return Some(request);
        }
        let active = QueueState::from_batch(batch, row)?;
        let request = self.begin(active.entries[active.cursor].destination.local()?)?;
        self.queue.commit(active);
        Some(request)
    }

    pub fn recover_local(&mut self, batch: &LocalBatch, row: usize) -> Option<OpenRequest> {
        (self.phase() == Phase::Failed
            && self.follows_batch(batch)
            && !self.queue.waiting()
            && self.queue_row() == Some(row)
            && self.queue_target() == Some(row))
        .then(|| {
            self.queue
                .active
                .entries
                .get(self.queue.active.cursor)?
                .destination
                .local()
        })
        .flatten()
        .and_then(|path| self.begin(path))
    }

    /// Current queue permutation in occurrence order.
    pub fn queue_order(&self) -> impl ExactSizeIterator<Item = usize> {
        self.queue.visible().entries.iter().map(|entry| entry.row)
    }

    /// Last row confirmed by the active queue's backend, in original batch order.
    pub fn queue_row(&self) -> Option<usize> {
        (!self.playing_insert())
            .then_some(self.queue.visible().confirmed)
            .flatten()
    }

    /// A failed switch stays navigable without pretending that it played.
    pub fn queue_target(&self) -> Option<usize> {
        self.queue.visible().target()
    }

    /// Whether manual navigation in `step` currently has a reachable target,
    /// matching `step_queue` (including queued/active `play_next` inserts and
    /// returning to a sole anchor).
    pub fn can_step_queue(&self, step: QueueStep) -> bool {
        let state = self.queue.visible();
        if state.target().is_none() {
            return false;
        }
        if state.entries.len() > 1 || state.playback.interrupted() {
            return true;
        }
        matches!(step, QueueStep::Next) && state.playback.has_next()
    }

    pub fn playback_mode(&self) -> PlaybackMode {
        self.queue.visible().playback_mode()
    }

    pub fn toggle_loop(&mut self) -> PlaybackMode {
        let looping = !self.queue.visible().looping;
        self.queue.active.looping = looping;
        if let Some(pending) = self.queue.live_pending_mut() {
            pending.state.looping = looping;
        }
        self.playback_mode()
    }

    pub fn set_playback_mode(&mut self, mode: PlaybackMode) {
        self.queue.active.set_playback_mode(mode);
        if let Some(pending) = self.queue.live_pending_mut() {
            pending.state.set_playback_mode(mode);
        }
    }

    pub fn cycle_playback_mode(&mut self) -> PlaybackMode {
        use PlaybackMode::*;
        let mode = match self.playback_mode() {
            Pause => Next,
            Next => RepeatAll,
            RepeatAll => Loop,
            Loop => Shuffle,
            Shuffle => Pause,
        };
        self.set_playback_mode(mode);
        mode
    }

    /// Manual navigation wraps even when automatic advancement would stop.
    pub fn step_queue(&mut self, step: QueueStep) -> Option<QueueAction> {
        let mut next = self.queue.visible().clone();
        if next.entries.len() < 2 && step == QueueStep::Previous && !next.playback.interrupted() {
            return None;
        }
        let sole_anchor = next.entries.len() == 1 && next.playback.interrupted();
        match next.playback.step(step) {
            InterludeStep::Play { media, index } => {
                return Some(QueueAction::Resolve(self.queue.stage(
                    next,
                    media,
                    Some(index),
                )?));
            }
            InterludeStep::Anchor => {}
            InterludeStep::Continue if sole_anchor => {}
            InterludeStep::Continue => next.step(step)?,
        }
        match &next.entries.get(next.cursor)?.destination {
            Destination::Local(path) => {
                let request = self.begin(path.clone())?;
                next.playback.clear_inserted_load();
                self.queue.commit(next);
                Some(QueueAction::Open(request))
            }
            Destination::Registered { media, .. } => {
                let media = *media;
                Some(QueueAction::Resolve(self.queue.stage(next, media, None)?))
            }
        }
    }

    /// Consume an observed end once, including when the policy is to stop.
    /// A replay must leave EOF before the same load can finish again.
    pub fn advance_on_eof(&mut self, id: LoadId) -> Option<QueueAction> {
        if !self.is_current(id)
            || self.phase() != Phase::Ended
            || self.eof_handled
            || self.queue.waiting()
        {
            return None;
        }
        if self.queue.active.playback.has_next() {
            // The pending request itself prevents duplicate dispatch. If its
            // grant fails, the original EOF must still reach the successor.
            return self.step_queue(QueueStep::Next);
        }
        self.eof_handled = true;
        let len = self.queue.active.entries.len();
        if self.queue.active.playback.interrupted() {
            // A manually queued interruption returns to the source successor.
            // Repeating a source must never loop an ephemeral insert.
            // A singleton has no distinct successor. Use the same one-time
            // return as manual Next, including its ordinary grant checks.
            if len == 1
                || self.queue.active.cursor + 1 < len
                || matches!(
                    self.queue.active.order,
                    PlaybackMode::RepeatAll | PlaybackMode::Shuffle
                )
            {
                return self.step_queue(QueueStep::Next);
            }
            return None;
        }
        match self.playback_mode() {
            PlaybackMode::Pause => None,
            PlaybackMode::Next if self.queue.active.cursor + 1 >= len => None,
            PlaybackMode::Loop => Some(QueueAction::Replay),
            PlaybackMode::RepeatAll | PlaybackMode::Shuffle if len <= 1 => {
                Some(QueueAction::Replay)
            }
            _ => self.step_queue(QueueStep::Next),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalInput, State};

    #[test]
    fn slideshow_scope_matches_the_queue_without_crossing_grants_or_deduplicating() {
        let batch = LocalBatch::route([
            LocalInput::File("a/one.png".into()),
            LocalInput::Listed("a/one.png".into()),
            LocalInput::Listed("b/two.png".into()),
            LocalInput::Listed("a/movie.mp4".into()),
            LocalInput::Listed("a/one.png".into()),
            LocalInput::File("b/two.png".into()),
            LocalInput::Unreadable,
        ]);
        let scope = |row| {
            batch
                .queue_members(row)
                .map(|(slot, _)| slot)
                .collect::<Vec<_>>()
        };
        assert_eq!(scope(0), [0, 5]);
        assert_eq!(scope(4), [1, 3, 4]);
        assert_eq!(scope(2), [2]);
        assert!(scope(6).is_empty());
        assert!(scope(8).is_empty());
        let mut player = Player::default();
        let request = player.open_batch(&batch, 4).unwrap();
        assert!(player.observe(request.id(), State::default()));
        assert_eq!(player.queue_order().collect::<Vec<_>>(), scope(4));
        for _ in 0..4 {
            player.cycle_playback_mode();
        }
        assert_eq!(player.playback_mode(), PlaybackMode::Shuffle);
        let mut active = player.queue_order().collect::<Vec<_>>();
        assert_eq!(active[0], 4);
        active.sort_unstable();
        assert_eq!(active, scope(4));
    }

    #[test]
    fn retry_does_not_start_a_new_shuffle_round() {
        let batch = LocalBatch::route(
            ["a.mp4", "b.mp4", "c.mp4", "d.mp4"].map(|path| LocalInput::File(path.into())),
        );
        let mut player = Player::default();
        let first = player.open_batch(&batch, 0).unwrap();
        assert!(player.observe(first.id(), State::default()));
        player.cycle_playback_mode();
        player.cycle_playback_mode();
        assert_eq!(player.cycle_playback_mode(), PlaybackMode::Shuffle);
        let Some(QueueAction::Open(next)) = player.step_queue(QueueStep::Next) else {
            panic!("expected a shuffle step");
        };
        let failed_row = player.queue_target().unwrap();
        let order = |queue: &Queue| {
            queue
                .active
                .entries
                .iter()
                .map(|item| item.row)
                .collect::<Vec<_>>()
        };
        let round = order(&player.queue);
        let cursor = player.queue.active.cursor;
        assert!(player.failed(next.id()));
        let retry = player.open_batch(&batch, failed_row).unwrap();
        assert_eq!(retry.path(), next.path());
        assert_ne!(retry.id(), next.id());
        assert_eq!(player.queue.active.cursor, cursor);
        assert_eq!(order(&player.queue), round);
    }
}
