//! Shared internal state-machine primitives reused across `iris-app` controllers:
//! - [`SingleFlightSlot`]: generation-fenced single-flight async job tracker.
//! - [`CoalescingJobSlot`]: in-flight job tracker with dirty-rerun coalescing.
//! - [`ShufflePlan`] / [`IndexedStep`]: round-based shuffle/sequential stepping.
//! - [`NavigationHistory`]: bounded back/forward navigation history stack.

use std::sync::{Arc, LazyLock};

use iris_core::catalog::ShuffleOrder;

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

impl IndexedStep {
    /// Empty and single-item lists have a definite result before any shuffle
    /// or direction is chosen. A missing selection can open the sole item.
    fn short_list(len: usize, current: Option<usize>, wrap: bool) -> Option<Self> {
        match (len, current, wrap) {
            (0, _, _) | (1, Some(_), false) => Some(Self::End),
            (1, Some(0), true) => Some(Self::Replay),
            (1, _, _) => Some(Self::Open(0)),
            _ => None,
        }
    }

    /// Manual Previous/Next wraps. With two or more items either direction
    /// selects a neighbor without having to generate a shuffle round for preview.
    pub(crate) fn can_open_neighbor(len: usize, current: Option<usize>) -> bool {
        Self::short_list(len, current, true).is_none_or(|step| matches!(step, Self::Open(_)))
    }
}

/// Lazily generated shuffle-round permutation with wrap-boundary repeat avoidance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShufflePlan {
    seed: u64,
    // Button previews and pending loads share the immutable permutation and
    // its lazy reverse index. Only a new round replaces the order.
    plan: Option<Arc<ShuffleOrder>>,
    /// Contiguous played slots ending at the next requested occurrence. Direct
    /// selections and round changes never imply that earlier slots were played.
    walked: Option<(bool, std::ops::Range<usize>)>,
    round: u64,
}

impl ShufflePlan {
    pub(crate) fn is_empty(&self) -> bool {
        self.plan.is_none() && self.walked.is_none()
    }

    pub(crate) fn clear(&mut self) {
        self.plan = None;
        self.walked = None;
        self.round = self.round.wrapping_add(1);
    }

    /// Only navigation and source installation may create an initial permutation.
    pub(crate) fn prepare(&mut self, len: usize) {
        if self.order().len() != len {
            self.plan = (len != 0).then(|| Arc::new(ShuffleOrder::new(len, self.seed)));
            self.round = self.round.wrapping_add(1);
        }
    }

    pub(crate) fn order(&self) -> &ShuffleOrder {
        static EMPTY: LazyLock<ShuffleOrder> = LazyLock::new(ShuffleOrder::default);
        self.plan.as_deref().unwrap_or(&EMPTY)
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
        if let Some(step) = IndexedStep::short_list(len, cur_ix, wrap) {
            return step;
        }
        let slot = if shuffle {
            self.prepare(len);
            cur_ix.and_then(|ix| self.order().slot(ix))
        } else {
            cur_ix
        };
        self.record_step(slot, delta, len, shuffle);
        let edge = if delta < 0 { len - 1 } else { 0 };
        let next = match slot {
            None => edge,
            Some(i) => match iris_core::catalog::step_index(len, i, delta, wrap && !shuffle) {
                Some(next) => next,
                None if wrap => {
                    self.seed = self.seed.wrapping_add(1);
                    self.round = self.round.wrapping_add(1);
                    self.plan = Some(Arc::new(ShuffleOrder::next(len, self.seed, cur_ix, delta)));
                    edge
                }
                None => return IndexedStep::End,
            },
        };
        let ix = if shuffle { self.order()[next] } else { next };
        if wrap && cur_ix == Some(ix) {
            IndexedStep::Replay
        } else {
            IndexedStep::Open(ix)
        }
    }
}

/// Bounded Back/Forward history for one workbench page container.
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

    pub(crate) fn replace(&mut self, entry: T) {
        self.current = Some(entry);
        self.forward_stack.clear();
    }

    pub(crate) fn current(&self) -> Option<&T> {
        self.current.as_ref()
    }

    pub(crate) fn current_mut(&mut self) -> Option<&mut T> {
        self.current.as_mut()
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

/// Above this many entries a sequence-style playlist renders as a number grid.
pub const NUMBER_GRID_MIN_ENTRIES: usize = 30;
/// Number grid columns.
pub const NUMBER_GRID_COLUMNS: usize = 6;
/// Number grid segment size in episode numbers, including missing episodes.
pub const NUMBER_GRID_SEGMENT: usize = 30;

/// Episode number of a sequence-style title: pure digits, 第 N 集 / 第 N 话 / 第 N 話, or PN.
pub fn episode_number(title: &str) -> Option<u32> {
    let t = title.trim();
    let digits = |s: &str| -> Option<u32> {
        let s = s.trim();
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    if let Some(n) = digits(t) {
        return Some(n);
    }
    if let Some(rest) = t.strip_prefix('P').or_else(|| t.strip_prefix('p')) {
        return digits(rest);
    }
    let rest = t.strip_prefix('第')?;
    let rest = rest
        .strip_suffix('集')
        .or_else(|| rest.strip_suffix('话'))
        .or_else(|| rest.strip_suffix('話'))?;
    digits(rest)
}

/// Parsed once per numbered playlist or catalog snapshot. Only narrow by
/// binary search when the provider's order permits it. In particular, a jump
/// to a repeated episode must keep choosing the first occurrence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpisodeNumbers {
    values: Box<[u32]>,
    ordered: bool,
}

impl EpisodeNumbers {
    pub fn new<'a>(titles: impl Iterator<Item = &'a str>) -> Option<Self> {
        let values: Box<[u32]> = titles
            .map(|title| episode_number(title).filter(|&n| n > 0))
            .collect::<Option<_>>()?;
        Some(Self {
            ordered: values.is_sorted(),
            values,
        })
    }

    pub fn at(&self, slot: usize) -> u32 {
        self.values[slot]
    }

    pub fn slots(&self, first: u32, last: u32) -> impl Iterator<Item = usize> + '_ {
        let range = if self.ordered {
            self.values.partition_point(|&n| n < first)..self.values.partition_point(|&n| n <= last)
        } else {
            0..self.values.len()
        };
        range.filter(move |&i| (first..=last).contains(&self.values[i]))
    }

    pub fn first_slot(&self, number: u32) -> Option<usize> {
        self.slots(number, number).next()
    }
}

/// One record per contiguous number range in provider order. Two runs may
/// have the same label, so the first source slot identifies the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EpisodeGridLayout {
    pub(crate) numbers: EpisodeNumbers,
    pub(crate) segments: Vec<(usize, usize, usize)>,
    segment_for_slot: Vec<usize>,
}

impl EpisodeGridLayout {
    pub(crate) fn new<'a>(titles: impl ExactSizeIterator<Item = &'a str>) -> Option<Self> {
        let len = titles.len();
        if len <= NUMBER_GRID_MIN_ENTRIES {
            return None;
        }
        let numbers = EpisodeNumbers::new(titles)?;
        let mut segments = Vec::new();
        let mut segment_for_slot = Vec::with_capacity(len);
        let mut max_number = 0;
        for (slot, &number) in numbers.values.iter().enumerate() {
            let number = number as usize;
            let from = (number - 1) / NUMBER_GRID_SEGMENT * NUMBER_GRID_SEGMENT + 1;
            max_number = max_number.max(number);
            if segments.last().is_none_or(|&(_, start, _)| start != from) {
                segments.push((slot, from, from.saturating_add(NUMBER_GRID_SEGMENT - 1)));
            }
            segment_for_slot.push(segments.len() - 1);
        }
        for (_, _, to) in &mut segments {
            *to = (*to).min(max_number);
        }
        Some(Self {
            numbers,
            segments,
            segment_for_slot,
        })
    }

    pub(crate) fn slot_len(&self) -> usize {
        self.segment_for_slot.len()
    }

    pub(crate) fn segment(&self, slot: usize) -> Option<usize> {
        self.segment_for_slot.get(slot).copied()
    }

    pub(crate) fn slots(&self, segment: usize) -> std::ops::Range<usize> {
        self.segments[segment].0
            ..self
                .segments
                .get(segment + 1)
                .map_or(self.slot_len(), |next| next.0)
    }

    pub(crate) fn row(&self, slot: usize) -> Option<std::ops::Range<usize>> {
        let slots = self.slots(self.segment(slot)?);
        let start = slot - (slot - slots.start) % NUMBER_GRID_COLUMNS;
        Some(start..(start + NUMBER_GRID_COLUMNS).min(slots.end))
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
        assert_eq!(slot.active.as_ref(), Some(&"a"));

        let g2 = slot.start("b");
        assert_ne!(g1, g2);
        assert_eq!(slot.finish_if(g1, |_| true), None);
        assert_eq!(slot.active.as_ref(), Some(&"b"));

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
    fn extreme_steps_respect_wrap_without_signed_overflow() {
        let mut plan = ShufflePlan::default();
        assert_eq!(
            plan.step(3, Some(1), isize::MAX, false, false),
            IndexedStep::End
        );
        assert_eq!(
            plan.step(3, Some(1), isize::MAX, true, false),
            IndexedStep::Open(2)
        );
        assert_eq!(
            plan.step(3, Some(1), isize::MIN, true, false),
            IndexedStep::Open(2)
        );
        plan.prepare(3);
        let mid = plan.order()[1];
        assert_eq!(
            plan.step(3, Some(mid), isize::MAX, false, true),
            IndexedStep::End
        );
        assert!(
            matches!(plan.step(3, Some(mid), isize::MAX, true, true), IndexedStep::Open(i) if i != mid)
        );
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

        let preview = plan.clone();
        assert!(std::ptr::eq(preview.order(), plan.order()));
        let IndexedStep::Open(wrapped_first) = plan.step(4, cur, 1, true, true) else {
            panic!("expected wrapped open");
        };
        assert_ne!(Some(wrapped_first), cur);
        assert_ne!(preview.round(), plan.round());
        assert_eq!(&preview.order()[..], visited);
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
