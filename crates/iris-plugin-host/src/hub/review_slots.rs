//! Unified bounded two-phase review slot table shared by package reviews and
//! network origin-consent reviews.
//!
//! Each slot moves through:
//! `Preparing` -> `AwaitingConfirm(R)` -> `Applying` (and `Cancelling` when
//! dismissed/expired while background preparation is still in flight, keeping
//! the bounded slot accounted for until the background job reports back).
//!
//! Slots in `Applying` are NEVER expired by deadline sweeps, preventing
//! in-flight disk/install commits from being aborted mid-write.
use iris_api::v2::Id;
use iris_base::rt::Deadline;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub(super) enum ReviewPhase<R> {
    Preparing,
    AwaitingConfirm(R),
    Applying,
}

pub(super) struct ReviewSlot<Meta, R> {
    pub window: Id,
    pub expires: Deadline,
    pub phase: ReviewPhase<R>,
    pub meta: Meta,
}

enum SlotEntry<Meta, R> {
    Active(ReviewSlot<Meta, R>),
    Cancelling,
}

pub(super) struct ReviewTable<Meta, R> {
    limit: usize,
    entries: BTreeMap<Id, SlotEntry<Meta, R>>,
}

impl<Meta, R> ReviewTable<Meta, R> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            entries: BTreeMap::new(),
        }
    }

    pub(super) fn is_full(&self) -> bool {
        self.entries.len() >= self.limit
    }

    pub(super) fn get(&self, id: &Id) -> Option<&ReviewSlot<Meta, R>> {
        match self.entries.get(id) {
            Some(SlotEntry::Active(slot)) => Some(slot),
            _ => None,
        }
    }

    pub(super) fn active_values(&self) -> impl Iterator<Item = &ReviewSlot<Meta, R>> {
        self.entries.values().filter_map(|entry| match entry {
            SlotEntry::Active(slot) => Some(slot),
            SlotEntry::Cancelling => None,
        })
    }

    pub(super) fn insert_preparing(&mut self, id: Id, window: Id, ttl: Duration, meta: Meta) {
        self.entries.insert(
            id,
            SlotEntry::Active(ReviewSlot {
                window,
                expires: Deadline::after(ttl),
                phase: ReviewPhase::Preparing,
                meta,
            }),
        );
    }

    pub(super) fn insert_ready(
        &mut self,
        id: Id,
        window: Id,
        ttl: Duration,
        meta: Meta,
        review: R,
    ) {
        self.entries.insert(
            id,
            SlotEntry::Active(ReviewSlot {
                window,
                expires: Deadline::after(ttl),
                phase: ReviewPhase::AwaitingConfirm(review),
                meta,
            }),
        );
    }

    /// Resolves a returning preparation job. If the slot was cancelled while
    /// preparing, frees the reserved slot and returns `None`.
    pub(super) fn finish_preparing(&mut self, id: Id) -> Option<&mut ReviewSlot<Meta, R>> {
        if matches!(self.entries.get(&id), Some(SlotEntry::Cancelling)) {
            self.entries.remove(&id);
            return None;
        }
        match self.entries.get_mut(&id) {
            Some(SlotEntry::Active(slot)) if matches!(slot.phase, ReviewPhase::Preparing) => {
                Some(slot)
            }
            _ => None,
        }
    }

    /// Transitions an `AwaitingConfirm(R)` slot into `Applying`, returning its
    /// metadata and the review payload to hand to the commit worker.
    pub(super) fn begin_applying(&mut self, id: Id) -> Option<(&mut Meta, R)> {
        let Some(SlotEntry::Active(slot)) = self.entries.get_mut(&id) else {
            return None;
        };
        if !matches!(slot.phase, ReviewPhase::AwaitingConfirm(_)) {
            return None;
        }
        let ReviewPhase::AwaitingConfirm(review) =
            std::mem::replace(&mut slot.phase, ReviewPhase::Applying)
        else {
            unreachable!();
        };
        Some((&mut slot.meta, review))
    }

    /// Dismisses a `Preparing` or `AwaitingConfirm` slot belonging to `window`.
    /// `Applying` slots cannot be dismissed once commit has started.
    pub(super) fn dismiss(&mut self, id: Id, window: Id) -> Option<ReviewSlot<Meta, R>> {
        let is_preparing = match self.entries.get(&id) {
            Some(SlotEntry::Active(slot))
                if slot.window == window && !matches!(slot.phase, ReviewPhase::Applying) =>
            {
                matches!(slot.phase, ReviewPhase::Preparing)
            }
            _ => return None,
        };
        if is_preparing {
            match self.entries.insert(id, SlotEntry::Cancelling) {
                Some(SlotEntry::Active(slot)) => Some(slot),
                _ => None,
            }
        } else {
            match self.entries.remove(&id) {
                Some(SlotEntry::Active(slot)) => Some(slot),
                _ => None,
            }
        }
    }

    pub(super) fn remove(&mut self, id: Id) -> Option<ReviewSlot<Meta, R>> {
        match self.entries.remove(&id) {
            Some(SlotEntry::Active(slot)) => Some(slot),
            _ => None,
        }
    }

    /// Drains all `Preparing` and `AwaitingConfirm` slots matching `should_expire`.
    /// `Applying` slots are never expired. `Preparing` slots transition to
    /// `Cancelling` until their worker job returns.
    pub(super) fn drain_expired(
        &mut self,
        mut should_expire: impl FnMut(&ReviewSlot<Meta, R>) -> bool,
    ) -> Vec<(Id, ReviewSlot<Meta, R>)> {
        let ids: Vec<(Id, bool)> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| match entry {
                SlotEntry::Active(slot)
                    if !matches!(slot.phase, ReviewPhase::Applying) && should_expire(slot) =>
                {
                    Some((id, matches!(slot.phase, ReviewPhase::Preparing)))
                }
                _ => None,
            })
            .collect();
        let mut drained = Vec::with_capacity(ids.len());
        for (id, is_preparing) in ids {
            let slot = if is_preparing {
                match self.entries.insert(id, SlotEntry::Cancelling) {
                    Some(SlotEntry::Active(slot)) => Some(slot),
                    _ => None,
                }
            } else {
                match self.entries.remove(&id) {
                    Some(SlotEntry::Active(slot)) => Some(slot),
                    _ => None,
                }
            };
            if let Some(slot) = slot {
                drained.push((id, slot));
            }
        }
        drained
    }

    /// Nearest expiration timeout across non-`Applying` active slots.
    pub(super) fn next_deadline(&self) -> Option<Duration> {
        let now = Instant::now();
        self.active_values()
            .filter(|slot| !matches!(slot.phase, ReviewPhase::Applying))
            .map(|slot| slot.expires.instant().saturating_duration_since(now))
            .min()
    }
}
