//! A local queue owns its input snapshot. The desktop rechecks each file
//! before opening it, including rows first seen in a directory listing.
use super::{LoadId, LocalBatch, OpenRequest, Phase, Player};
use std::{
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    sync::{Arc, Weak},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackMode {
    #[default]
    Pause,
    Next,
    RepeatAll,
    Loop,
    Shuffle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueStep {
    Previous,
    Next,
}

pub enum QueueAction {
    Open(OpenRequest),
    Replay,
}

struct Entry {
    row: usize,
    path: PathBuf,
}

#[derive(Default)]
pub(super) struct Queue {
    gesture: Weak<()>,
    entries: Vec<Entry>,
    cursor: usize,
    confirmed: Option<usize>,
    order: PlaybackMode,
    looping: bool,
}

impl Queue {
    fn from_batch(batch: &LocalBatch, row: usize) -> Option<Self> {
        let selected = batch
            .items()
            .get(row)
            .filter(|item| item.intent().can_play())?;
        let parent = selected.path()?.parent();
        let entries: Vec<_> = batch
            .items()
            .iter()
            .enumerate()
            .filter_map(|(row, item)| {
                let path = item.path()?;
                if !item.intent().can_play()
                    || item.listed != selected.listed
                    || (item.listed && path.parent() != parent)
                {
                    return None;
                }
                Some(Entry {
                    row,
                    path: path.to_owned(),
                })
            })
            .collect();
        let cursor = entries.iter().position(|entry| entry.row == row)?;
        let order = if !selected.listed && entries.len() > 1 {
            PlaybackMode::Next
        } else {
            PlaybackMode::Pause
        };
        Some(Self {
            gesture: Arc::downgrade(&batch.gesture),
            entries,
            cursor,
            order,
            ..Self::default()
        })
    }

    pub(super) fn confirm(&mut self) {
        self.confirmed = self.target();
    }

    fn target(&self) -> Option<usize> {
        self.entries.get(self.cursor).map(|entry| entry.row)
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

    fn step(&mut self, step: QueueStep) -> Option<PathBuf> {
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
        Some(self.entries[next].path.clone())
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
        if self.queue.gesture.ptr_eq(&Arc::downgrade(&batch.gesture))
            && let Some(cursor) = self.queue.entries.iter().position(|item| item.row == row)
        {
            let request = self.begin(self.queue.entries[cursor].path.clone())?;
            // Retrying the same row changes the load, not its place in this
            // shuffle round. Otherwise already played rows can return early.
            if self.queue.cursor != cursor {
                self.queue.cursor = cursor;
                if self.queue.order == PlaybackMode::Shuffle {
                    self.queue.start_shuffle();
                }
            }
            return Some(request);
        }
        let queue = Queue::from_batch(batch, row)?;
        let request = self.begin(queue.entries[queue.cursor].path.clone())?;
        self.queue = queue;
        Some(request)
    }

    /// Last row confirmed by the active queue's backend, in original batch order.
    pub fn queue_row(&self) -> Option<usize> {
        self.queue.confirmed
    }

    /// A failed switch stays navigable without pretending that it played.
    pub fn queue_target(&self) -> Option<usize> {
        self.queue.target()
    }

    pub fn playback_mode(&self) -> PlaybackMode {
        if self.queue.looping {
            PlaybackMode::Loop
        } else {
            self.queue.order
        }
    }

    pub fn toggle_loop(&mut self) -> PlaybackMode {
        self.queue.looping = !self.queue.looping;
        self.playback_mode()
    }

    pub fn cycle_playback_mode(&mut self) -> PlaybackMode {
        use PlaybackMode::*;
        let mode = match self.playback_mode() {
            Pause => Next,
            Next => RepeatAll,
            RepeatAll => return self.toggle_loop(),
            Loop => Shuffle,
            Shuffle => Pause,
        };
        if self.queue.order != mode {
            if mode == Shuffle {
                self.queue.start_shuffle();
            } else if self.queue.order == Shuffle {
                self.queue.restore_order();
            }
        }
        self.queue.looping = false;
        self.queue.order = mode;
        mode
    }

    /// Manual navigation wraps even when automatic advancement would stop.
    pub fn step_queue(&mut self, step: QueueStep) -> Option<QueueAction> {
        let path = self.queue.step(step)?;
        self.begin(path).map(QueueAction::Open)
    }

    /// Consume an observed end once, including when the policy is to stop.
    /// A replay must leave EOF before the same load can finish again.
    pub fn advance_on_eof(&mut self, id: LoadId) -> Option<QueueAction> {
        if !self.is_current(id) || self.phase() != Phase::Ended || self.eof_handled {
            return None;
        }
        self.eof_handled = true;
        let len = self.queue.entries.len();
        match self.playback_mode() {
            PlaybackMode::Pause => None,
            PlaybackMode::Next if self.queue.cursor + 1 >= len => None,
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
                .entries
                .iter()
                .map(|item| item.row)
                .collect::<Vec<_>>()
        };
        let round = order(&player.queue);
        let cursor = player.queue.cursor;
        assert!(player.failed(next.id()));
        let retry = player.open_batch(&batch, failed_row).unwrap();
        assert_eq!(retry.path(), next.path());
        assert_ne!(retry.id(), next.id());
        assert_eq!(player.queue.cursor, cursor);
        assert_eq!(order(&player.queue), round);
    }
}
