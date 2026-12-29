//! One per-window deadline. Pointer motion moves this deadline without
//! starting a new timer on every input event.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Idle {
    deadline: Option<Instant>,
    pub hidden: bool,
}

impl Idle {
    pub fn activity(&mut self, now: Instant, delay: Duration, can_hide: bool) {
        self.deadline = can_hide.then(|| now + delay);
        self.hidden = false;
    }

    /// A delayed callback can only hide a still-eligible toolbar.
    pub fn tick(&mut self, now: Instant, can_hide: bool) -> Option<Duration> {
        let deadline = self.deadline?;
        if !can_hide {
            self.deadline = None;
            return None;
        }
        if now < deadline {
            return Some(deadline.duration_since(now));
        }
        self.deadline = None;
        self.hidden = true;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn motion_before_timeout_extends_only_the_remaining_delay() {
        let t = Instant::now();
        let delay = Duration::from_secs(2);
        let mut idle = Idle::default();
        idle.activity(t, delay, true);
        idle.activity(t + Duration::from_millis(1500), delay, true);
        assert_eq!(
            idle.tick(t + delay, true),
            Some(Duration::from_millis(1500))
        );
        assert!(!idle.hidden);
        assert_eq!(idle.tick(t + Duration::from_millis(3500), true), None);
        assert!(idle.hidden);
        idle.activity(t + delay * 2, delay, true);
        assert!(!idle.hidden);
    }
    #[test]
    fn dialog_focus_pause_and_fullscreen_exit_invalidate_old_timers() {
        let t = Instant::now();
        let delay = Duration::from_secs(1);
        let mut idle = Idle::default();
        idle.activity(t, delay, true);
        assert_eq!(idle.tick(t + delay, false), None);
        assert_eq!(idle.tick(t + delay * 2, true), None);
        assert!(!idle.hidden);
        idle.activity(t + delay * 2, delay, true);
        idle.activity(t + delay * 2, delay, false);
        assert_eq!(idle.tick(t + delay * 3, true), None);
        assert!(!idle.hidden);
    }
}
