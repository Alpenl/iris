//! Which bars lie on the picture right now. The pointer calls the title bar at
//! the upper edge and the controls at the lower one, each on its own. One
//! deadline puts them away when the pointer rests there or leaves the window.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hidden {
    pub header: bool,
    pub dock: bool,
}

/// Heights at the window edges in which the pointer calls the bars.
#[derive(Clone, Copy)]
pub struct Zones {
    pub window: f32,
    pub header: f32,
    pub dock: f32,
    /// Another panel lies under the pointer and keeps the lower edge.
    pub covered: bool,
}

#[derive(Default)]
pub struct Idle {
    deadline: Option<Instant>,
    rested: bool,
    inside: bool,
    pressed: bool,
    /// What the last frame drew.
    pub drawn: Hidden,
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
    /// Bars that something holds are checked again later.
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

    pub fn hidden(&self, y: f32, zones: Zones) -> Hidden {
        // A slider keeps its bar while the drag strays from it, and dragging
        // the window must not call one.
        if self.pressed {
            return self.drawn;
        }
        let away = self.rested || !self.inside;
        Hidden {
            header: away || y > zones.header,
            dock: away || zones.covered || y < zones.window - zones.dock,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELAY: Duration = Duration::from_secs(2);
    const ZONES: Zones = Zones {
        window: 600.,
        header: 32.,
        dock: 90.,
        covered: false,
    };
    const NONE: Hidden = Hidden {
        header: true,
        dock: true,
    };

    fn moved(now: Instant) -> Idle {
        let mut idle = Idle::default();
        idle.pointer(true, false);
        idle.activity(now, DELAY);
        idle
    }

    #[test]
    fn each_edge_calls_only_its_own_bar_and_the_middle_calls_none() {
        let idle = moved(Instant::now());
        assert_eq!(idle.hidden(300., ZONES), NONE);
        let top = idle.hidden(10., ZONES);
        assert!(!top.header && top.dock);
        let bottom = idle.hidden(590., ZONES);
        assert!(bottom.header && !bottom.dock);
        let covered = Zones {
            covered: true,
            ..ZONES
        };
        assert_eq!(idle.hidden(590., covered), NONE);
    }

    #[test]
    fn a_pointer_that_rests_on_a_bar_or_leaves_across_it_puts_it_away() {
        let t = Instant::now();
        let mut idle = moved(t);
        idle.activity(t + DELAY / 2, DELAY);
        assert_eq!(idle.tick(t + DELAY, DELAY, false), Some(DELAY / 2));
        assert!(!idle.hidden(10., ZONES).header);
        assert_eq!(idle.tick(t + DELAY * 2, DELAY, false), None);
        assert_eq!(idle.hidden(10., ZONES), NONE);
        idle.activity(t + DELAY * 3, DELAY);
        assert!(!idle.hidden(10., ZONES).header);
        idle.pointer(false, false);
        assert_eq!(idle.hidden(10., ZONES), NONE);
    }

    #[test]
    fn a_press_keeps_the_drawn_bars_and_a_held_bar_is_checked_again() {
        let t = Instant::now();
        let mut idle = moved(t);
        idle.drawn = idle.hidden(590., ZONES);
        idle.pointer(false, true);
        assert_eq!(idle.hidden(300., ZONES), idle.drawn);
        assert_eq!(idle.tick(t + DELAY * 2, DELAY, false), Some(DELAY));
        idle.pointer(true, false);
        assert_eq!(idle.hidden(300., ZONES), NONE);
        assert_eq!(idle.tick(t + DELAY * 4, DELAY, true), Some(DELAY));
        assert_eq!(idle.tick(t + DELAY * 5, DELAY, false), None);
    }
}
