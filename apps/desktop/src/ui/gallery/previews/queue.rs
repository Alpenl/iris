//! A cancelled decode keeps its slot until the worker returns. Fast wheel
//! gestures can replace a viewport, never append a backlog of work.
use super::Row;
use iris_base::rt::CancelToken;
use std::collections::{HashMap, HashSet, hash_map::Entry};

pub(super) const PARALLEL: usize = 3;
const CACHE_FLOOR: usize = 80;
// A 7,168 logical-pixel-high compact list fits this cap. Larger virtual
// displays still cannot allocate arbitrary numbers of tiles in one window.
const MAX_VISIBLE: usize = 256;

#[derive(Clone)]
pub(super) struct Job {
    pub index: usize,
    pub row: Row,
    pub stop: CancelToken,
}

pub(super) struct Queue<F> {
    visible: Vec<(usize, Row)>,
    visible_ids: HashSet<u64>,
    complete: HashMap<u64, Result<(), F>>,
    working: Vec<Job>,
}

impl<F> Default for Queue<F> {
    fn default() -> Self {
        Self {
            visible: Vec::new(),
            visible_ids: HashSet::new(),
            complete: HashMap::new(),
            working: Vec::new(),
        }
    }
}

impl<F> Queue<F> {
    pub fn show(&mut self, rows: impl Iterator<Item = (usize, Row)>) {
        // Bound the input walk too, even if a layout reports a huge range
        // of mixed or entirely rows without pictures.
        let visible: Vec<_> = rows
            .take(MAX_VISIBLE * 2)
            .filter(|(_, row)| row.pictured())
            .take(MAX_VISIBLE)
            .collect();
        if visible == self.visible {
            return;
        }
        let keep: HashSet<_> = visible.iter().map(|(_, row)| row.id).collect();
        for job in &self.working {
            if !visible.contains(&(job.index, job.row)) {
                job.stop.cancel();
            }
        }
        self.complete.retain(|id, _| keep.contains(id));
        self.visible = visible;
        self.visible_ids = keep;
    }

    pub fn cancel(&mut self) {
        self.visible.clear();
        self.visible_ids.clear();
        self.complete.clear();
        for job in &self.working {
            job.stop.cancel();
        }
    }

    pub fn invalidate(&mut self, slot: usize) {
        if let Some((_, row)) = self.visible.iter().find(|(_, row)| row.slot == slot) {
            self.complete.remove(&row.id);
            if let Some(old) = self.working.iter().find(|job| job.row == *row) {
                old.stop.cancel();
            }
        }
    }

    pub fn claim(&mut self) -> Option<Job> {
        if self.working.len() >= PARALLEL {
            return None;
        }
        let (index, row) = *self.visible.iter().find(|(_, row)| {
            !self.complete.contains_key(&row.id)
                && !self.working.iter().any(|active| active.row.id == row.id)
        })?;
        let job = Job {
            index,
            row,
            stop: CancelToken::new(),
        };
        self.working.push(job.clone());
        Some(job)
    }

    /// Only a live request may touch the atlas or publish a retry control.
    pub fn finish(&mut self, job: &Job, publish: impl FnOnce() -> Result<(), F>) -> bool {
        let Some(at) = self
            .working
            .iter()
            .position(|active| active.stop.same_token(&job.stop))
        else {
            return false;
        };
        let active = self.working.swap_remove(at);
        if active.stop.is_cancelled() || !self.visible.contains(&(active.index, active.row)) {
            return false;
        }
        let Entry::Vacant(entry) = self.complete.entry(active.row.id) else {
            return false;
        };
        entry.insert(publish());
        true
    }

    pub fn verified(&self, id: u64) -> bool {
        matches!(self.complete.get(&id), Some(Ok(())))
    }

    pub fn failure(&self, id: u64) -> Option<&F> {
        self.complete.get(&id)?.as_ref().err()
    }

    pub fn retry(&mut self, row: Row, ticket: &F) -> bool
    where
        F: PartialEq,
    {
        if !self.visible.iter().any(|(_, active)| *active == row)
            || self.failure(row.id) != Some(ticket)
        {
            return false;
        }
        self.complete.remove(&row.id);
        true
    }

    pub fn capacity(&self) -> usize {
        CACHE_FLOOR.max(self.visible.len())
    }

    pub fn visible(&self, id: u64) -> bool {
        self.visible_ids.contains(&id)
    }

    pub fn active_count(&self) -> usize {
        self.working.len()
    }

    pub fn pending_count(&self) -> usize {
        self.visible
            .iter()
            .filter(|(_, row)| {
                !self.complete.contains_key(&row.id)
                    && !self.working.iter().any(|active| active.row.id == row.id)
            })
            .count()
    }
}

impl<F> Drop for Queue<F> {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(slot: usize) -> Row {
        Row {
            id: slot as u64 + 9,
            slot,
            photo: slot.is_multiple_of(2),
            video: false,
        }
    }

    fn indexed(slot: usize) -> (usize, Row) {
        (slot, entry(slot))
    }

    #[test]
    fn a_filtered_index_is_not_a_batch_slot_and_reprojection_cancels_the_old_layout() {
        let mut jobs = Queue::<u64>::default();
        let photo = entry(396);
        jobs.show([(199, photo)].into_iter());
        let old = jobs.claim().unwrap();
        assert_eq!((old.index, old.row.slot), (199, 396));
        jobs.show([(396, photo)].into_iter());
        assert!(old.stop.is_cancelled());
        assert!(!jobs.finish(&old, || panic!("old layout")));
        assert_eq!(jobs.claim().unwrap().index, 396);
    }

    #[test]
    fn failed_item_stays_idle_until_one_fresh_retry_and_a_stale_button_cannot_retry_again() {
        let mut jobs = Queue::<u64>::default();
        let row = entry(398);
        jobs.show([(398, row)].into_iter());
        let first = jobs.claim().unwrap();
        assert!(jobs.finish(&first, || Err(77)));
        for _ in 0..100 {
            jobs.show([(398, row)].into_iter());
            assert!(jobs.claim().is_none());
        }
        assert_eq!(jobs.failure(row.id), Some(&77));
        assert!(!jobs.verified(row.id));
        assert!(!jobs.retry(entry(396), &77));
        assert!(jobs.retry(row, &77));
        assert!(!jobs.retry(row, &77));
        let second = jobs.claim().unwrap();
        assert!(!jobs.finish(&first, || panic!("retired attempt")));
        assert!(jobs.finish(&second, || Err(78)));
        assert!(!jobs.retry(row, &77));
        assert!(jobs.retry(row, &78));
        let current = jobs.claim().unwrap();
        assert!(jobs.finish(&current, || Ok(())));
        assert!(jobs.verified(row.id));
        assert_eq!(jobs.failure(row.id), None);
        assert!(!jobs.retry(row, &78));
        assert!(jobs.claim().is_none());
    }

    #[test]
    fn a_cancelled_result_never_reaches_the_image_cache_after_rapid_remounts() {
        let mut jobs = Queue::<u64>::default();
        jobs.show((0..12).map(indexed));
        let old = jobs.claim().unwrap();
        for first in 0..398 {
            jobs.cancel();
            jobs.show((first..first + 8).map(indexed));
        }
        assert!(!jobs.finish(&old, || panic!("would allocate a stale atlas image")));
        let new = jobs.claim().unwrap();
        assert_eq!(new.row.slot, 398);
        assert!(jobs.finish(&new, || Err(21)));
        jobs.show((0..11).map(indexed));
        assert!(jobs.failure(new.row.id).is_none());
        assert!(!jobs.retry(new.row, &21));
    }

    #[test]
    fn rapid_scroll_cannot_launch_more_until_cancelled_work_releases_slots() {
        let mut jobs = Queue::<u64>::default();
        jobs.show((60..90).map(indexed));
        let a = jobs.claim().unwrap();
        let b = jobs.claim().unwrap();
        let c = jobs.claim().unwrap();
        assert_eq!([a.row.slot, b.row.slot, c.row.slot], [60, 62, 64]);
        assert!(jobs.claim().is_none());
        for start in 100..300 {
            jobs.show((start..start + 12).map(indexed));
            assert!(jobs.claim().is_none());
        }
        assert!(a.stop.is_cancelled() && b.stop.is_cancelled() && c.stop.is_cancelled());
        assert!(!jobs.finish(&b, || Ok(())));
        let latest = jobs.claim().unwrap();
        assert_eq!(latest.row.slot, 300);
        assert!(jobs.claim().is_none());
        assert!(!jobs.finish(&b, || Ok(())));
        assert!(!jobs.finish(&a, || Ok(())));
        assert!(!jobs.finish(&c, || Ok(())));
        assert!(jobs.finish(&latest, || Ok(())));
        assert!(jobs.verified(latest.row.id));
        assert!(!jobs.verified(a.row.id));
    }

    #[test]
    fn a_reused_slot_is_not_a_completed_revision_and_hidden_views_have_no_demand() {
        let mut jobs = Queue::<u64>::default();
        jobs.show((70..71).map(indexed));
        let old = jobs.claim().unwrap();
        jobs.cancel();
        assert!(jobs.claim().is_none());
        jobs.show((70..71).map(indexed));
        assert!(!jobs.finish(&old, || Ok(())));
        assert!(!jobs.verified(old.row.id));
        let current = jobs.claim().unwrap();
        assert!(jobs.finish(&current, || Ok(())));
        assert!(!jobs.finish(&old, || Ok(())));
        jobs.show((69..72).map(indexed));
        assert!(jobs.claim().is_none());
        jobs.show((1..2).map(indexed));
        assert!(jobs.claim().is_none());
        assert!(!jobs.verified(old.row.id));
        jobs.show((70..71).map(indexed));
        let live = jobs.claim().unwrap();
        drop(jobs);
        assert!(live.stop.is_cancelled());
    }

    #[test]
    fn cap_uses_visible_photos_not_the_length_of_the_catalog() {
        let mut jobs = Queue::<u64>::default();
        jobs.show((0..10).map(indexed));
        assert_eq!(jobs.capacity(), 80);
        jobs.show((0..398).map(indexed));
        assert_eq!(jobs.capacity(), 199);
        assert!(jobs.visible(entry(396).id));
        assert!(!jobs.visible(entry(397).id));
        jobs.show((0..usize::MAX).map(indexed));
        assert_eq!(jobs.capacity(), 256);
        assert!(!jobs.visible(entry(512).id));
        jobs.show((0..usize::MAX).map(|index| {
            assert!(index < 512);
            indexed(1)
        }));
        assert!(jobs.claim().is_none());
    }

    #[test]
    fn reselecting_neighbors_in_one_viewport_retires_each_failure_before_rechecking() {
        let mut jobs = Queue::<u64>::default();
        let a = Row {
            id: 397,
            slot: 396,
            photo: true,
            video: false,
        };
        let b = Row {
            id: 398,
            slot: 397,
            photo: true,
            video: false,
        };
        let visible = [(395, a), (396, b)];
        jobs.show(visible.into_iter());
        let failed = jobs.claim().unwrap();
        let cached = jobs.claim().unwrap();
        assert!(jobs.finish(&failed, || Err(1)));
        assert!(jobs.finish(&cached, || Ok(())));
        jobs.invalidate(b.slot);
        jobs.show(visible.into_iter());
        assert!(!jobs.verified(b.id));
        assert_eq!(jobs.failure(a.id), Some(&1));
        let removed = jobs.claim().unwrap();
        assert_eq!(removed.row, b);
        assert!(jobs.finish(&removed, || Err(2)));
        jobs.invalidate(a.slot);
        assert!(!jobs.retry(a, &1));
        let still_missing = jobs.claim().unwrap();
        assert!(jobs.finish(&still_missing, || Err(3)));
        assert!(!jobs.retry(a, &1));
        jobs.invalidate(b.slot);
        assert!(!jobs.retry(b, &2));
        let restored = jobs.claim().unwrap();
        assert!(jobs.finish(&restored, || Ok(())));
        assert!(jobs.verified(b.id));
        assert_eq!(jobs.failure(a.id), Some(&3));
        assert!(jobs.claim().is_none());
    }

    #[test]
    fn retry_rechecks_a_visible_file_and_retires_only_its_pending_work() {
        let mut jobs = Queue::<u64>::default();
        jobs.show((40..46).map(indexed));
        let mut jobs_in_hand = [
            jobs.claim().unwrap(),
            jobs.claim().unwrap(),
            jobs.claim().unwrap(),
        ];
        for j in &jobs_in_hand[..2] {
            assert!(jobs.finish(j, || Ok(())));
        }
        jobs.invalidate(42);
        assert!(jobs.verified(entry(40).id));
        assert!(!jobs.verified(entry(42).id));
        jobs_in_hand[1] = jobs.claim().unwrap();
        assert_eq!(jobs_in_hand[1].row.slot, 42);
        assert!(!jobs_in_hand[2].stop.is_cancelled());
        jobs.invalidate(42);
        assert!(!jobs.finish(&jobs_in_hand[1], || Ok(())));
        assert!(jobs.finish(&jobs_in_hand[2], || Ok(())));
        assert_eq!(jobs.claim().unwrap().row.slot, 42);
    }

    #[test]
    fn active_and_pending_counts_reflect_real_worker_backlog() {
        let mut jobs = Queue::<u64>::default();
        assert_eq!((jobs.active_count(), jobs.pending_count()), (0, 0));
        jobs.show((0..10).map(indexed)); // 5 photo rows: 0, 2, 4, 6, 8
        assert_eq!((jobs.active_count(), jobs.pending_count()), (0, 5));
        let a = jobs.claim().unwrap();
        let b = jobs.claim().unwrap();
        assert_eq!((jobs.active_count(), jobs.pending_count()), (2, 3));
        assert!(jobs.finish(&a, || Ok(())));
        assert_eq!((jobs.active_count(), jobs.pending_count()), (1, 3));
        jobs.cancel();
        assert_eq!((jobs.active_count(), jobs.pending_count()), (1, 0));
        assert!(!jobs.finish(&b, || Ok(())));
        assert_eq!((jobs.active_count(), jobs.pending_count()), (0, 0));
    }
}
