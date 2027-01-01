//! The image value is opaque here. Only the owning window can release its
//! atlas entry, including after a failed revalidation of an older picture.
use std::collections::{HashMap, VecDeque};

pub(super) struct Cache<V> {
    entries: HashMap<u64, (V, u64)>,
    order: VecDeque<(u64, u64)>,
    clock: u64,
    stale: usize,
}

impl<V> Default for Cache<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            clock: 0,
            stale: 0,
        }
    }
}

impl<V> Cache<V> {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, id: u64) -> Option<&V> {
        self.entries.get(&id).map(|(value, _)| value)
    }

    fn next_stamp(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn compact_if_needed(&mut self) {
        if self.stale > self.entries.len().saturating_mul(2) + 64 {
            let entries = &self.entries;
            self.order
                .retain(|&(id, stamp)| entries.get(&id).is_some_and(|(_, cur)| *cur == stamp));
            self.stale = 0;
        }
    }

    /// Only a successful stamp check can refresh an existing tile.
    pub fn promote(&mut self, id: u64) -> bool {
        let stamp = self.next_stamp();
        let Some((_, current)) = self.entries.get_mut(&id) else {
            return false;
        };
        *current = stamp;
        self.stale += 1;
        self.order.push_back((id, stamp));
        self.compact_if_needed();
        true
    }

    pub fn replace(&mut self, id: u64, value: Option<V>) -> Option<V> {
        let previous = match value {
            Some(next) => {
                let stamp = self.next_stamp();
                let old = self.entries.insert(id, (next, stamp)).map(|(v, _)| v);
                if old.is_some() {
                    self.stale += 1;
                }
                self.order.push_back((id, stamp));
                old
            }
            None => {
                let old = self.entries.remove(&id).map(|(v, _)| v);
                if old.is_some() {
                    self.stale += 1;
                }
                old
            }
        };
        self.compact_if_needed();
        previous
    }

    /// Evict in least-recently-validated order, preserving every visible row.
    /// Visit only until enough entries are evicted, preserving relative order
    /// of kept entries at the front without touching the remaining queue.
    pub fn trim(&mut self, limit: usize, keep: impl Fn(u64) -> bool, mut release: impl FnMut(V)) {
        let mut excess = self.entries.len().saturating_sub(limit);
        if excess == 0 {
            return;
        }
        let mut kept = Vec::new();
        while excess > 0 {
            let Some((id, stamp)) = self.order.pop_front() else {
                break;
            };
            if self.entries.get(&id).map(|(_, cur)| *cur) != Some(stamp) {
                self.stale = self.stale.saturating_sub(1);
                continue;
            }
            if keep(id) {
                kept.push((id, stamp));
            } else if let Some((value, _)) = self.entries.remove(&id) {
                release(value);
                excess -= 1;
            }
        }
        for entry in kept.into_iter().rev() {
            self.order.push_front(entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Cache;

    #[test]
    fn shrinking_beyond_the_floor_then_hiding_releases_each_atlas_entry_once() {
        let mut tiles = Cache::default();
        let mut released = Vec::new();
        for id in 0..200 {
            assert_eq!(tiles.replace(id, Some(id)), None);
        }
        assert!(tiles.promote(0));
        tiles.trim(80, |id| (8..19).contains(&id), |value| released.push(value));
        assert_eq!(released.len(), 120);
        assert_eq!(&released[..8], &[1, 2, 3, 4, 5, 6, 7, 19]);
        for id in 8..19 {
            assert_eq!(tiles.get(id), Some(&id));
        }
        assert!(tiles.get(0).is_some());
        assert!(!tiles.promote(19));
        tiles.trim(0, |_| false, |value| released.push(value));
        tiles.trim(0, |_| false, |_| panic!("released twice"));
        released.sort_unstable();
        assert_eq!(released, (0..200).collect::<Vec<_>>());
    }

    #[test]
    fn failed_refresh_retires_only_the_previous_picture_and_never_promotes_a_missing_entry() {
        let mut tiles = Cache::default();
        assert_eq!(tiles.replace(7, Some("old")), None);
        assert_eq!(tiles.replace(8, Some("other occurrence")), None);
        assert_eq!(tiles.replace(7, Some("replaced")), Some("old"));
        assert_eq!(tiles.replace(7, None), Some("replaced"));
        assert_eq!(tiles.get(7), None);
        assert!(!tiles.promote(7));
        assert_eq!(tiles.get(8), Some(&"other occurrence"));
        assert_eq!(tiles.replace(7, None), None);
    }

    #[test]
    fn long_mixed_catalog_does_not_pin_old_rows_or_grow_the_cache() {
        let mut tiles = Cache::default();
        let mut released = Vec::new();
        for start in (0..398_u64).step_by(7) {
            let visible = start..(start + 13).min(398);
            for id in visible.clone().filter(|id| id.is_multiple_of(2)) {
                if !tiles.promote(id) {
                    assert_eq!(tiles.replace(id, Some(id)), None);
                }
                tiles.trim(80, |id| visible.contains(&id), |value| released.push(value));
                assert!(tiles.len() <= 80);
            }
            assert!(
                visible
                    .filter(|id| id.is_multiple_of(2))
                    .all(|id| tiles.get(id) == Some(&id))
            );
        }
        assert_eq!(released.len(), 199 - 80);
        tiles.trim(0, |_| false, |value| released.push(value));
        released.sort_unstable();
        assert_eq!(released, (0..398).step_by(2).collect::<Vec<_>>());
    }

    #[test]
    fn repeated_promotions_and_removals_preserve_exact_lru_order_and_compact() {
        let mut tiles = Cache::default();
        for id in 0..10 {
            tiles.replace(id, Some(id));
        }
        for _ in 0..100 {
            assert!(tiles.promote(0));
            assert!(tiles.promote(1));
        }
        assert_eq!(tiles.replace(2, None), Some(2));
        let mut evicted = Vec::new();
        tiles.trim(4, |id| id == 3, |v| evicted.push(v));
        assert_eq!(evicted, [4, 5, 6, 7, 8]);
        assert_eq!(tiles.get(3), Some(&3));
        assert_eq!(tiles.get(9), Some(&9));
        assert_eq!(tiles.get(0), Some(&0));
        assert_eq!(tiles.get(1), Some(&1));
    }
}
