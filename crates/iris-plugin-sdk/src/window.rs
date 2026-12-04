//! Per-window state table enforcing the host's 4-window ControlStore cap and
//! explicit [`Generation`] transition handling.

use iris_api::v2::{Generation, Id};
use std::collections::BTreeMap;
use std::ops::Index;

/// Maximum concurrent windows tracked by a single ControlStore guest.
pub const MAX_WINDOWS: usize = 4;

struct WindowEntry<S> {
    generation: Generation,
    state: S,
}

/// Temporarily detached per-window state for handlers that also need mutable
/// access to plugin-wide state (including sibling windows).
pub struct WindowLease<S> {
    window: Id,
    generation: Generation,
    reset: Option<(Generation, Generation)>,
    pub state: S,
}

impl<S> WindowLease<S> {
    pub fn window(&self) -> Id {
        self.window
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    /// Returns `Some((old_generation, new_generation))` when an existing window
    /// advanced to a new host scope before this event.
    pub fn generation_changed(&self) -> Option<(Generation, Generation)> {
        self.reset
    }
}

/// Bounded map of per-window guest state keyed by host window [`Id`].
pub struct WindowMap<S> {
    entries: BTreeMap<Id, WindowEntry<S>>,
    limit: usize,
}

impl<S> Default for WindowMap<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> WindowMap<S> {
    pub fn new() -> Self {
        Self::with_limit(MAX_WINDOWS)
    }

    pub fn with_limit(limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            limit: limit.clamp(1, MAX_WINDOWS),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains_key(&self, window: &Id) -> bool {
        self.entries.contains_key(window)
    }

    pub fn get(&self, window: &Id) -> Option<&S> {
        self.entries.get(window).map(|entry| &entry.state)
    }

    pub fn get_mut(&mut self, window: &Id) -> Option<&mut S> {
        self.entries.get_mut(window).map(|entry| &mut entry.state)
    }

    pub fn generation(&self, window: &Id) -> Option<Generation> {
        self.entries.get(window).map(|entry| entry.generation)
    }

    pub fn remove(&mut self, window: Id) -> Option<S> {
        self.entries.remove(&window).map(|entry| entry.state)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn values(&self) -> impl Iterator<Item = &S> {
        self.entries.values().map(|entry| &entry.state)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut S> {
        self.entries.values_mut().map(|entry| &mut entry.state)
    }

    pub fn iter(&self) -> impl Iterator<Item = (Id, &S)> {
        self.entries.iter().map(|(&id, entry)| (id, &entry.state))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (Id, &mut S)> {
        self.entries
            .iter_mut()
            .map(|(&id, entry)| (id, &mut entry.state))
    }

    /// Route an event for `window` at `generation`, returning `None` if the
    /// 4-window cap is already full for an unseen window.
    ///
    /// `on_reset(state, old_generation, new_generation)` runs only when an
    /// already-tracked window transitions to a new `Generation`.
    pub fn route<R>(
        &mut self,
        window: Id,
        generation: Generation,
        on_reset: impl FnOnce(&mut S, Generation, Generation),
        f: impl FnOnce(&mut S) -> R,
    ) -> Option<R>
    where
        S: Default,
    {
        if !self.entries.contains_key(&window) && self.entries.len() >= self.limit {
            return None;
        }
        let entry = self.entries.entry(window).or_insert_with(|| WindowEntry {
            generation,
            state: S::default(),
        });
        if entry.generation != generation {
            let old = entry.generation;
            entry.generation = generation;
            on_reset(&mut entry.state, old, generation);
        }
        Some(f(&mut entry.state))
    }

    /// Temporarily detach `window`'s state so callers can inspect or mutate
    /// sibling windows before returning it via [`Self::checkin`].
    pub fn checkout(&mut self, window: Id, generation: Generation) -> Option<WindowLease<S>>
    where
        S: Default,
    {
        if let Some(entry) = self.entries.remove(&window) {
            let reset = (entry.generation != generation).then_some((entry.generation, generation));
            Some(WindowLease {
                window,
                generation,
                reset,
                state: entry.state,
            })
        } else if self.entries.len() >= self.limit {
            None
        } else {
            Some(WindowLease {
                window,
                generation,
                reset: None,
                state: S::default(),
            })
        }
    }

    /// Re-insert a lease previously detached with [`Self::checkout`].
    pub fn checkin(&mut self, lease: WindowLease<S>) {
        self.entries.insert(
            lease.window,
            WindowEntry {
                generation: lease.generation,
                state: lease.state,
            },
        );
    }
}

impl<S> Index<&Id> for WindowMap<S> {
    type Output = S;

    fn index(&self, window: &Id) -> &Self::Output {
        &self.entries[window].state
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_WINDOWS, WindowMap};
    use iris_api::v2::{Generation, Id};

    #[test]
    fn enforces_four_window_cap_and_tracks_generation_transitions() {
        let mut map: WindowMap<Vec<u64>> = WindowMap::new();
        let gen0 = Generation::default();
        let gen1 = Generation {
            media: Id(1),
            ..gen0
        };

        for w in 1..=(MAX_WINDOWS as u64) {
            let mut resets = 0;
            let got = map.route(
                Id(w),
                gen0,
                |_, _, _| resets += 1,
                |state| {
                    state.push(w);
                    state.len()
                },
            );
            assert_eq!(got, Some(1));
            assert_eq!(resets, 0, "fresh window must not fire on_reset");
        }
        assert!(map.route(Id(5), gen0, |_, _, _| {}, |_| ()).is_none());

        let mut seen_transition = None;
        map.route(
            Id(1),
            gen1,
            |state, old, next| {
                seen_transition = Some((old, next));
                state.clear();
            },
            |state| state.push(99),
        )
        .unwrap();
        assert_eq!(seen_transition, Some((gen0, gen1)));
        assert_eq!(map[&Id(1)], vec![99]);
        assert_eq!(map.generation(&Id(1)), Some(gen1));

        assert_eq!(map.remove(Id(1)), Some(vec![99]));
        let lease = map.checkout(Id(5), gen0).expect("freed slot available");
        assert_eq!(lease.generation_changed(), None);
        map.checkin(lease);
        assert_eq!(map.len(), MAX_WINDOWS);
    }
}
