//! The image value is opaque here. Only the owning window can release its
//! atlas entry, including after a failed revalidation of an older picture.
use std::collections::VecDeque;

pub(super) struct Cache<V>(VecDeque<(u64, V)>);

impl<V> Default for Cache<V> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<V> Cache<V> {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn get(&self, id: u64) -> Option<&V> {
        self.0
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, value)| value)
    }

    fn remove(&mut self, id: u64) -> Option<V> {
        let index = self.0.iter().position(|(key, _)| *key == id)?;
        Some(self.0.remove(index)?.1)
    }

    /// Only a successful stamp check can refresh an existing tile.
    pub fn promote(&mut self, id: u64) -> bool {
        let Some(value) = self.remove(id) else {
            return false;
        };
        self.0.push_back((id, value));
        true
    }

    pub fn replace(&mut self, id: u64, value: Option<V>) -> Option<V> {
        let previous = self.remove(id);
        if let Some(next) = value {
            self.0.push_back((id, next));
        }
        previous
    }

    /// Evict in least-recently-validated order, preserving every visible row.
    /// Visit each entry at most once even after a large viewport shrinks.
    pub fn trim(&mut self, limit: usize, keep: impl Fn(u64) -> bool, mut release: impl FnMut(V)) {
        let mut excess = self.0.len().saturating_sub(limit);
        if excess == 0 {
            return;
        }
        for _ in 0..self.0.len() {
            let Some((id, value)) = self.0.pop_front() else {
                break;
            };
            if excess == 0 || keep(id) {
                self.0.push_back((id, value));
            } else {
                release(value);
                excess -= 1;
            }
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
                assert!(tiles.0.len() <= 80);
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
}
