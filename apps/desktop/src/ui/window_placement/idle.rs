//! Whether the controls lie on the picture right now. The pointer calls them
//! anywhere on the picture. One deadline puts them away when it rests there,
//! and leaving the picture does so at once.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Idle {
    deadline: Option<Instant>,
    rested: bool,
    inside: bool,
    pressed: bool,
    /// What the last frame drew.
    pub drawn: bool,
}

impl Idle {
    pub fn pointer(&mut self, inside: bool, pressed: bool) {
        self.inside = inside;
        self.pressed = pressed;
    }

    #[inline]
    pub fn is_pressed(&self) -> bool {
        self.pressed
    }

    pub fn activity(&mut self, now: Instant, delay: Duration) {
        self.deadline = Some(now + delay);
        self.rested = false;
    }

    /// Time until the next check, or `None` once the pointer has rested.
    /// Controls that something holds are checked again later.
    pub fn tick(&mut self, now: Instant, delay: Duration, held: bool) -> Option<Duration> {
        if held || self.pressed {
            self.deadline = Some(now + delay);
        }
        let deadline = self.deadline?;
        if now < deadline {
            return Some(deadline.duration_since(now));
        }
        self.deadline = None;
        self.rested = true;
        None
    }

    pub fn shown(&self) -> bool {
        // A slider keeps the controls while the drag strays from it, and
        // dragging the window must not call them.
        if self.pressed {
            return self.drawn;
        }
        self.inside && !self.rested
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELAY: Duration = Duration::from_secs(2);

    fn moved(now: Instant) -> Idle {
        let mut idle = Idle::default();
        idle.pointer(true, false);
        idle.activity(now, DELAY);
        idle
    }

    #[test]
    fn a_pointer_that_rests_or_leaves_the_picture_puts_the_controls_away() {
        let t = Instant::now();
        let mut idle = moved(t);
        idle.activity(t + DELAY / 2, DELAY);
        assert_eq!(idle.tick(t + DELAY, DELAY, false), Some(DELAY / 2));
        assert!(idle.shown());
        assert_eq!(idle.tick(t + DELAY * 2, DELAY, false), None);
        assert!(!idle.shown());
        idle.activity(t + DELAY * 3, DELAY);
        assert!(idle.shown());
        idle.pointer(false, false);
        assert!(!idle.shown());
    }

    #[test]
    fn a_press_keeps_what_is_drawn_and_held_controls_are_checked_again() {
        let t = Instant::now();
        let mut idle = moved(t);
        idle.drawn = true;
        idle.pointer(false, true);
        assert!(idle.shown());
        assert_eq!(idle.tick(t + DELAY * 2, DELAY, false), Some(DELAY));
        idle.drawn = false;
        idle.pointer(true, true);
        assert!(!idle.shown());
        idle.pointer(true, false);
        assert!(idle.shown());
        assert_eq!(idle.tick(t + DELAY * 4, DELAY, true), Some(DELAY));
        assert_eq!(idle.tick(t + DELAY * 5, DELAY, false), None);
    }
}
