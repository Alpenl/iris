//! A slideshow is a walk over one snapshot of the actual queue. Only row
//! slots survive here, never files, decoded pictures or a second player.
use std::{
    collections::HashSet,
    hash::{BuildHasher, RandomState},
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Span {
    #[default]
    All,
    Start(usize),
    Range(usize, usize),
}

impl Span {
    pub fn mark(self, slot: usize) -> Self {
        match self {
            Self::All => Self::Start(slot),
            Self::Start(at) if at != slot => Self::Range(at.min(slot), at.max(slot)),
            _ => Self::All,
        }
    }

    pub fn anchor(self, current: usize) -> Option<usize> {
        match self {
            Self::All => Some(current),
            Self::Range(first, last) if (first..=last).contains(&current) => Some(current),
            Self::Range(first, _) => Some(first),
            Self::Start(_) => None,
        }
    }
}

enum Delay {
    Loading { paused: bool },
    Waiting(Rc<Instant>),
    Paused(Duration),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Ignored,
    Timed,
    Exhausted,
}

pub struct Sequence {
    slots: Vec<usize>,
    at: usize,
    shuffle: bool,
    delay: Delay,
    failed: HashSet<usize>,
}

impl Sequence {
    pub fn new(
        photos: impl IntoIterator<Item = usize>,
        span: Span,
        current: usize,
        shuffle: bool,
    ) -> Option<Self> {
        let start = span.anchor(current)?;
        let mut slots: Vec<_> = photos.into_iter().collect();
        if let Span::Range(first, last) = span {
            // A mark outside this grant cannot silently extend or shrink it.
            if !slots.contains(&first) || !slots.contains(&last) {
                return None;
            }
            slots.retain(|slot| (first..=last).contains(slot));
        }
        if slots.len() < 2 {
            return None;
        }
        let mut at = slots.iter().position(|slot| *slot == start)?;
        if shuffle {
            slots.swap(0, at);
            at = 0;
            permute(&mut slots[1..]);
        }
        Some(Self {
            slots,
            at,
            shuffle,
            delay: Delay::Loading { paused: false },
            failed: HashSet::new(),
        })
    }

    pub fn slot(&self) -> usize {
        self.slots[self.at]
    }

    pub fn position(&self) -> (usize, usize) {
        (self.at + 1, self.slots.len())
    }

    pub fn shuffled(&self) -> bool {
        self.shuffle
    }

    pub fn choose(&mut self, slot: usize) -> bool {
        let Some(index) = self.slots.iter().position(|s| *s == slot) else {
            return false;
        };
        self.select(index);
        true
    }

    fn select(&mut self, index: usize) {
        self.at = index;
        self.delay = Delay::Loading {
            paused: self.paused(),
        };
    }

    pub fn step(&mut self, forward: bool) {
        let n = self.slots.len();
        let index = (self.at + if forward { 1 } else { n - 1 }) % n;
        if forward && self.shuffle && index == 0 {
            let previous = self.slot();
            permute(&mut self.slots);
            if self.slots[0] == previous {
                self.slots.swap(0, n - 1);
            }
        }
        self.select(index);
    }

    pub fn paused(&self) -> bool {
        matches!(
            self.delay,
            Delay::Paused(_) | Delay::Loading { paused: true }
        )
    }

    pub fn alarm(&self) -> Option<Rc<Instant>> {
        match &self.delay {
            Delay::Waiting(when) => Some(when.clone()),
            _ => None,
        }
    }

    pub fn owns(&self, alarm: &Rc<Instant>) -> bool {
        matches!(&self.delay, Delay::Waiting(active) if Rc::ptr_eq(active, alarm))
    }

    pub fn toggle(&mut self, now: Instant) {
        self.delay = match &self.delay {
            Delay::Loading { paused } => Delay::Loading { paused: !paused },
            Delay::Waiting(end) => Delay::Paused(end.saturating_duration_since(now)),
            Delay::Paused(left) => Delay::Waiting(Rc::new(now + *left)),
        };
    }

    pub fn reset_interval(&mut self, now: Instant, interval: Duration) {
        self.delay = match self.delay {
            Delay::Loading { .. } => return,
            Delay::Paused(_) => Delay::Paused(interval),
            Delay::Waiting(_) => Delay::Waiting(Rc::new(now + interval)),
        };
    }

    pub fn settle(&mut self, ready: bool, now: Instant, interval: Duration) -> Outcome {
        let Delay::Loading { paused } = self.delay else {
            // Further animation frames must never push the deadline back.
            return Outcome::Ignored;
        };
        if ready {
            self.failed.clear();
        } else {
            self.failed.insert(self.slot());
            if self.failed.len() == self.slots.len() {
                return Outcome::Exhausted;
            }
        }
        self.delay = if paused {
            Delay::Paused(interval)
        } else {
            Delay::Waiting(Rc::new(now + interval))
        };
        Outcome::Timed
    }
}

fn permute(slots: &mut [usize]) {
    let random = RandomState::new();
    for end in (1..slots.len()).rev() {
        slots.swap(end, random.hash_one(end) as usize % (end + 1));
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
