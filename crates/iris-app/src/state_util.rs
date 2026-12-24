//! Shared internal state-machine primitives reused across `iris-app` controllers:
//! - [`SingleFlightSlot`]: generation-fenced single-flight async job tracker.
//! - [`CoalescingJobSlot`]: in-flight job tracker with dirty-rerun coalescing.
//! - [`ShufflePlan`] / [`IndexedStep`]: round-based shuffle/sequential stepping.
//! - [`NavigationHistory`]: bounded back/forward navigation history stack.

/// Shared upper bound for Back/Forward navigation history stacks in custom workbenches.
pub(crate) const MAX_NAVIGATION_HISTORY_DEPTH: usize = 64;

/// Generation-fenced single-flight async job slot.
///
/// Guarantees that stale completions from superseded generations never clear or overwrite
/// an active newer job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SingleFlightSlot<T> {
    generation: u64,
    active: Option<T>,
}

impl<T> Default for SingleFlightSlot<T> {
    fn default() -> Self {
        Self {
            generation: 0,
            active: None,
        }
    }
}

impl<T> SingleFlightSlot<T> {
    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn active(&self) -> Option<&T> {
        self.active.as_ref()
    }

    /// Bumps the generation and clears any active job, returning the new generation.
    pub(crate) fn invalidate(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.active = None;
        self.generation
    }

    /// Bumps the generation and installs a new active job, returning its fenced generation.
    pub(crate) fn start(&mut self, payload: T) -> u64 {
        self.start_with(|_| payload)
    }

    /// Bumps the generation and constructs the active job from the new generation.
    pub(crate) fn start_with(&mut self, build: impl FnOnce(u64) -> T) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        let generation = self.generation;
        self.active = Some(build(generation));
        generation
    }

    /// Installs an active job at the current generation if no job is currently in flight.
    /// Returns `Some(generation)` when started, or `None` if already active.
    pub(crate) fn start_at_current(&mut self, payload: T) -> Option<u64> {
        if self.active.is_some() {
            return None;
        }
        self.active = Some(payload);
        Some(self.generation)
    }

    /// Completes and removes the active job only if `generation` matches and `pred` holds.
    pub(crate) fn finish_if(
        &mut self,
        generation: u64,
        pred: impl FnOnce(&T) -> bool,
    ) -> Option<T> {
        if self.generation == generation && self.active.as_ref().is_some_and(pred) {
            self.active.take()
        } else {
            None
        }
    }

    /// Clears the active job without bumping the generation.
    pub(crate) fn clear_active(&mut self) -> Option<T> {
        self.active.take()
    }

    /// Clears the active job if `pred` holds, without bumping the generation.
    pub(crate) fn clear_if(&mut self, pred: impl FnOnce(&T) -> bool) -> Option<T> {
        if self.active.as_ref().is_some_and(pred) {
            self.active.take()
        } else {
            None
        }
    }
}

/// Coalescing in-flight job slot: while one job runs, additional mutations or refresh
/// requests set `rerun_pending` so a single follow-up job runs after completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CoalescingJobSlot<T> {
    active: Option<T>,
    rerun_pending: bool,
}

impl<T> Default for CoalescingJobSlot<T> {
    fn default() -> Self {
        Self {
            active: None,
            rerun_pending: false,
        }
    }
}

impl<T> CoalescingJobSlot<T> {
    pub(crate) const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn active(&self) -> Option<&T> {
        self.active.as_ref()
    }

    pub(crate) const fn is_rerun_pending(&self) -> bool {
        self.rerun_pending
    }

    /// Marks that a follow-up rerun is needed once the current active job completes.
    pub(crate) fn mark_rerun(&mut self) {
        if self.active.is_some() {
            self.rerun_pending = true;
        }
    }

    /// Starts a new active job and clears any prior `rerun_pending` flag.
    pub(crate) fn start(&mut self, job: T) {
        self.active = Some(job);
        self.rerun_pending = false;
    }

    /// Completes the active job when `pred` matches, returning `(job, rerun_pending)`.
    pub(crate) fn finish_if(&mut self, pred: impl FnOnce(&T) -> bool) -> Option<(T, bool)> {
        if self.active.as_ref().is_some_and(pred) {
            let job = self.active.take()?;
            let rerun = std::mem::take(&mut self.rerun_pending);
            Some((job, rerun))
        } else {
            None
        }
    }

    /// Clears any active job and resets `rerun_pending`.
    pub(crate) fn clear(&mut self) -> Option<T> {
        self.rerun_pending = false;
        self.active.take()
    }
}

/// Result of stepping an indexed sequence by `delta` with optional wrap and shuffle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexedStep {
    Replay,
    Open(usize),
    End,
}

/// Lazily generated shuffle-round permutation with wrap-boundary repeat avoidance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShufflePlan {
    seed: u64,
    plan: Vec<usize>,
    /// Contiguous played slots ending at the next requested occurrence. Direct
    /// selections and round changes never imply that earlier slots were played.
    walked: Option<(bool, std::ops::Range<usize>)>,
    round: u64,
}

impl ShufflePlan {
    pub(crate) fn is_empty(&self) -> bool {
        self.plan.is_empty() && self.walked.is_none()
    }

    pub(crate) fn clear(&mut self) {
        self.plan.clear();
        self.walked = None;
        self.round = self.round.wrapping_add(1);
    }

    /// Only navigation and source installation may create an initial permutation.
    pub(crate) fn prepare(&mut self, len: usize) {
        if self.plan.len() != len {
            self.plan = iris_core::catalog::build_shuffle_plan(len, self.seed);
            self.round = self.round.wrapping_add(1);
        }
    }

    pub(crate) fn order(&self) -> &[usize] {
        &self.plan
    }

    pub(crate) fn round(&self) -> u64 {
        self.round
    }

    pub(crate) fn played_slots(
        &self,
        anchor: Option<usize>,
        shuffle: bool,
    ) -> std::ops::Range<usize> {
        self.walked
            .as_ref()
            .filter(|(shuffled, range)| *shuffled == shuffle && Some(range.end) == anchor)
            .map(|(_, range)| range.clone())
            .unwrap_or_default()
    }

    fn record_step(&mut self, slot: Option<usize>, delta: isize, len: usize, shuffle: bool) {
        let Some(slot) = slot else {
            self.walked = None;
            return;
        };
        let previous = self.played_slots(Some(slot), shuffle);
        let start = if previous.is_empty() {
            slot
        } else {
            previous.start
        };
        self.walked = match delta {
            1 if slot + 1 < len => Some((shuffle, start..slot + 1)),
            -1 if start < slot => Some((shuffle, start..slot - 1)),
            _ => None,
        };
    }

    /// Steps through `len` playable slots, honoring `wrap` and lazily built shuffle rounds.
    pub(crate) fn step(
        &mut self,
        len: usize,
        cur_ix: Option<usize>,
        delta: isize,
        wrap: bool,
        shuffle: bool,
    ) -> IndexedStep {
        if len == 0 {
            return IndexedStep::End;
        }
        if len == 1 {
            return if wrap {
                if cur_ix == Some(0) {
                    IndexedStep::Replay
                } else {
                    IndexedStep::Open(0)
                }
            } else if cur_ix.is_some() {
                IndexedStep::End
            } else {
                IndexedStep::Open(0)
            };
        }
        let next_ix = if shuffle {
            self.prepare(len);
            let cur_slot = cur_ix.and_then(|ix| self.plan.iter().position(|&p| p == ix));
            self.record_step(cur_slot, delta, len, true);
            match cur_slot {
                Some(slot) => {
                    let raw = slot as isize + delta;
                    if raw >= 0 && (raw as usize) < len {
                        Some(self.plan[raw as usize])
                    } else if wrap {
                        self.seed = self.seed.wrapping_add(1);
                        self.round = self.round.wrapping_add(1);
                        self.plan = if delta < 0 {
                            iris_core::catalog::build_shuffle_plan_avoiding_last(
                                len, self.seed, cur_ix,
                            )
                        } else {
                            iris_core::catalog::build_shuffle_plan_avoiding_first(
                                len, self.seed, cur_ix,
                            )
                        };
                        if delta < 0 {
                            self.plan.last().copied()
                        } else {
                            self.plan.first().copied()
                        }
                    } else {
                        None
                    }
                }
                None => {
                    if delta < 0 {
                        self.plan.last().copied()
                    } else {
                        self.plan.first().copied()
                    }
                }
            }
        } else {
            self.record_step(cur_ix, delta, len, false);
            match cur_ix {
                Some(i) => {
                    let raw = i as isize + delta;
                    if wrap {
                        Some(raw.rem_euclid(len as isize) as usize)
                    } else if raw >= 0 && (raw as usize) < len {
                        Some(raw as usize)
                    } else {
                        None
                    }
                }
                None => Some(if delta < 0 { len - 1 } else { 0 }),
            }
        };
        match next_ix {
            Some(ix) if wrap && cur_ix == Some(ix) => IndexedStep::Replay,
            Some(ix) => IndexedStep::Open(ix),
            None => IndexedStep::End,
        }
    }
}

/// Bounded Back/Forward navigation history stack shared by workbench page navigation
/// and catalog visit navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NavigationHistory<T> {
    current: Option<T>,
    back_stack: Vec<T>,
    forward_stack: Vec<T>,
    max_depth: usize,
}

impl<T> Default for NavigationHistory<T> {
    fn default() -> Self {
        Self::new(MAX_NAVIGATION_HISTORY_DEPTH)
    }
}

impl<T> NavigationHistory<T> {
    pub(crate) fn new(max_depth: usize) -> Self {
        Self {
            current: None,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            max_depth: max_depth.max(1),
        }
    }

    pub(crate) fn with_initial(initial: T, max_depth: usize) -> Self {
        Self {
            current: Some(initial),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            max_depth: max_depth.max(1),
        }
    }

    pub(crate) fn current(&self) -> Option<&T> {
        self.current.as_ref()
    }

    pub(crate) fn back_stack(&self) -> &[T] {
        &self.back_stack
    }

    pub(crate) fn forward_stack(&self) -> &[T] {
        &self.forward_stack
    }

    pub(crate) fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub(crate) fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    /// Pushes `next` as current, moving the prior current entry onto `back_stack` (capped at
    /// `max_depth`) and clearing `forward_stack`.
    pub(crate) fn push(&mut self, next: T) {
        if let Some(prev) = self.current.replace(next) {
            if self.back_stack.len() >= self.max_depth {
                self.back_stack.remove(0);
            }
            self.back_stack.push(prev);
        }
        self.forward_stack.clear();
    }

    /// Pops the previous entry from `back_stack`, pushing current onto `forward_stack` (capped).
    pub(crate) fn go_back(&mut self) -> Option<T>
    where
        T: Clone,
    {
        let prev = self.back_stack.pop()?;
        if let Some(cur) = self.current.replace(prev.clone()) {
            if self.forward_stack.len() >= self.max_depth {
                self.forward_stack.remove(0);
            }
            self.forward_stack.push(cur);
        }
        Some(prev)
    }

    /// Pops the next entry from `forward_stack`, pushing current onto `back_stack` (capped).
    pub(crate) fn go_forward(&mut self) -> Option<T>
    where
        T: Clone,
    {
        let next = self.forward_stack.pop()?;
        if let Some(cur) = self.current.replace(next.clone()) {
            if self.back_stack.len() >= self.max_depth {
                self.back_stack.remove(0);
            }
            self.back_stack.push(cur);
        }
        Some(next)
    }

    /// Retains only entries matching `pred` across `back_stack`, `forward_stack`, and `current`.
    pub(crate) fn retain(&mut self, mut pred: impl FnMut(&T) -> bool) {
        self.back_stack.retain(|entry| pred(entry));
        self.forward_stack.retain(|entry| pred(entry));
        if self.current.as_ref().is_some_and(|entry| !pred(entry)) {
            self.current = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_flight_slot_fences_stale_generations() {
        let mut slot: SingleFlightSlot<&'static str> = SingleFlightSlot::default();
        assert!(!slot.is_active());

        let g1 = slot.start("a");
        assert_eq!(slot.generation(), g1);
        assert_eq!(slot.active(), Some(&"a"));

        let g2 = slot.start("b");
        assert_ne!(g1, g2);
        assert_eq!(slot.finish_if(g1, |_| true), None);
        assert_eq!(slot.active(), Some(&"b"));

        assert_eq!(slot.finish_if(g2, |v| *v == "wrong"), None);
        assert_eq!(slot.finish_if(g2, |v| *v == "b"), Some("b"));
        assert!(!slot.is_active());

        // `start_at_current` refuses overlapping jobs and invalidation fences in-flight jobs.
        let g_cur = slot.start_at_current("c").expect("start idle");
        assert_eq!(g_cur, g2);
        assert_eq!(slot.start_at_current("d"), None);
        let g3 = slot.invalidate();
        assert!(!slot.is_active());
        assert_eq!(slot.finish_if(g_cur, |_| true), None);
        assert_ne!(g3, g_cur);
    }

    #[test]
    fn coalescing_job_slot_tracks_dirty_reruns() {
        let mut slot: CoalescingJobSlot<u64> = CoalescingJobSlot::default();
        slot.mark_rerun();
        assert!(!slot.is_rerun_pending());

        slot.start(1);
        assert!(slot.is_active());
        assert!(!slot.is_rerun_pending());
        slot.mark_rerun();
        assert!(slot.is_rerun_pending());

        assert_eq!(slot.finish_if(|&id| id == 999), None);
        assert!(slot.is_active());
        assert_eq!(slot.finish_if(|&id| id == 1), Some((1, true)));
        assert!(!slot.is_active());
        assert!(!slot.is_rerun_pending());
    }

    #[test]
    fn shuffle_plan_steps_sequential_single_and_wrapped_rounds_without_boundary_repeat() {
        let mut plan = ShufflePlan::default();
        assert_eq!(plan.step(0, None, 1, true, false), IndexedStep::End);
        assert_eq!(plan.step(1, Some(0), 1, true, false), IndexedStep::Replay);
        assert_eq!(plan.step(1, Some(0), 1, false, false), IndexedStep::End);
        assert_eq!(plan.step(1, None, 1, false, false), IndexedStep::Open(0));

        // Walk an entire 4-item shuffle round and verify wrap avoids repeating the last item.
        let mut visited = Vec::new();
        let mut cur = None;
        for _ in 0..4 {
            let IndexedStep::Open(ix) = plan.step(4, cur, 1, true, true) else {
                panic!("expected open");
            };
            visited.push(ix);
            cur = Some(ix);
        }
        let mut sorted = visited.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![0, 1, 2, 3]);

        let IndexedStep::Open(wrapped_first) = plan.step(4, cur, 1, true, true) else {
            panic!("expected wrapped open");
        };
        assert_ne!(Some(wrapped_first), cur);
    }

    #[test]
    fn navigation_history_bounds_depth_and_retains_entries() {
        let mut hist = NavigationHistory::with_initial(0usize, 3);
        for i in 1..=5 {
            hist.push(i);
        }
        assert_eq!(hist.current(), Some(&5));
        assert_eq!(hist.back_stack(), &[2, 3, 4]);
        assert!(!hist.can_go_forward());

        assert_eq!(hist.go_back(), Some(4));
        assert_eq!(hist.current(), Some(&4));
        assert_eq!(hist.forward_stack(), &[5]);

        assert_eq!(hist.go_forward(), Some(5));
        assert_eq!(hist.current(), Some(&5));
        assert!(hist.forward_stack().is_empty());

        hist.retain(|&v| v % 2 == 0);
        assert_eq!(hist.current(), None);
        assert_eq!(hist.back_stack(), &[2, 4]);
    }
}
