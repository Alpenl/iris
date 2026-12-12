//! Pure, thread-free photo slideshow state machine (`3s` / `5s` / `10s` intervals)
//! with automatic pause guards on zoom/pan, blocking overlays, or non-photo media.

use std::time::{Duration, Instant};

use iris_core::library::Kind;
use iris_core::locale::UiLocale;

/// Supported auto-advance intervals for the photo slideshow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlideshowInterval {
    Sec3,
    #[default]
    Sec5,
    Sec10,
}

impl SlideshowInterval {
    pub const ALL: &'static [Self] = &[Self::Sec3, Self::Sec5, Self::Sec10];

    pub const fn duration(self) -> Duration {
        match self {
            Self::Sec3 => Duration::from_secs(3),
            Self::Sec5 => Duration::from_secs(5),
            Self::Sec10 => Duration::from_secs(10),
        }
    }

    pub const fn secs(self) -> u64 {
        match self {
            Self::Sec3 => 3,
            Self::Sec5 => 5,
            Self::Sec10 => 10,
        }
    }

    pub const fn label(self) -> &'static str {
        self.label_for(UiLocale::ZhHans)
    }

    pub const fn label_for(self, locale: UiLocale) -> &'static str {
        match self {
            Self::Sec3 => locale.pick("3 秒", "3s"),
            Self::Sec5 => locale.pick("5 秒", "5s"),
            Self::Sec10 => locale.pick("10 秒", "10s"),
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Sec3 => Self::Sec5,
            Self::Sec5 => Self::Sec10,
            Self::Sec10 => Self::Sec3,
        }
    }
}

/// Viewport and media conditions sampled on each async slideshow tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlideshowContext {
    pub media_kind: Option<Kind>,
    pub zoomed_or_panned: bool,
    pub overlay_open: bool,
    pub load_pending: bool,
}

/// Decision emitted by [`SlideshowState::on_tick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlideshowTick {
    /// Slideshow is stopped or the timer belongs to an older generation.
    Inactive,
    /// Active media changed away from [`Kind::Photo`]; slideshow stops itself.
    StopNonPhoto,
    /// Time until the next tick while blocked or still displaying this photo.
    Hold(Duration),
    /// Advance to the next photo now.
    Advance,
}

/// Pure photo slideshow coordinator driven by a GPUI async timer (zero OS threads).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlideshowState {
    active: bool,
    interval: SlideshowInterval,
    generation: u64,
    ready_at: Option<Instant>,
}

impl SlideshowState {
    pub const fn new() -> Self {
        Self {
            active: false,
            interval: SlideshowInterval::Sec5,
            generation: 0,
            ready_at: None,
        }
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub const fn interval(&self) -> SlideshowInterval {
        self.interval
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Toggles active state and bumps `generation` so superseded async timers exit.
    pub fn toggle(&mut self) -> bool {
        self.active = !self.active;
        self.ready_at = None;
        self.generation = self.generation.wrapping_add(1);
        self.active
    }

    /// Explicitly stops the slideshow and bumps `generation`. Returns `true` if it was active.
    pub fn stop(&mut self) -> bool {
        if !self.active {
            return false;
        }
        self.active = false;
        self.ready_at = None;
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// Updates interval and bumps `generation` if active so callers reschedule promptly.
    pub fn set_interval(&mut self, interval: SlideshowInterval) -> bool {
        if self.interval == interval {
            return false;
        }
        self.interval = interval;
        if self.active {
            self.generation = self.generation.wrapping_add(1);
        }
        true
    }

    /// A manual page turn or slow decode may finish just before the old tick.
    /// Keep the running timer and its original folder / queue scope.
    pub fn photo_ready(&mut self, now: Instant) {
        if self.active {
            self.ready_at = Some(now);
        }
    }

    /// Evaluates one elapsed interval tick for `generation`.
    pub fn on_tick(
        &mut self,
        generation: u64,
        ctx: SlideshowContext,
        now: Instant,
    ) -> SlideshowTick {
        if !self.active || generation != self.generation {
            return SlideshowTick::Inactive;
        }
        if ctx.media_kind != Some(Kind::Photo) {
            self.stop();
            return SlideshowTick::StopNonPhoto;
        }
        let interval = self.interval.duration();
        if ctx.zoomed_or_panned || ctx.overlay_open || ctx.load_pending {
            return SlideshowTick::Hold(interval);
        }
        if let Some(ready) = self.ready_at {
            let remaining = interval.saturating_sub(now.saturating_duration_since(ready));
            if !remaining.is_zero() {
                return SlideshowTick::Hold(remaining);
            }
        }
        SlideshowTick::Advance
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use iris_core::library::Kind;

    use super::{SlideshowContext, SlideshowInterval, SlideshowState, SlideshowTick};

    fn photo_ctx() -> SlideshowContext {
        SlideshowContext {
            media_kind: Some(Kind::Photo),
            zoomed_or_panned: false,
            overlay_open: false,
            load_pending: false,
        }
    }

    #[test]
    fn slideshow_toggle_intervals_and_generation_fencing() {
        let now = Instant::now();
        let mut s = SlideshowState::new();
        assert!(!s.is_active());
        assert_eq!(s.interval(), SlideshowInterval::Sec5);
        assert_eq!(s.interval().duration(), Duration::from_secs(5));
        assert_eq!(
            s.on_tick(s.generation(), photo_ctx(), now),
            SlideshowTick::Inactive
        );

        assert!(s.toggle());
        let g1 = s.generation();
        assert!(s.is_active());
        assert_eq!(s.on_tick(g1, photo_ctx(), now), SlideshowTick::Advance);

        // Changing interval bumps generation so stale timers are ignored.
        assert!(s.set_interval(SlideshowInterval::Sec3));
        assert_eq!(s.interval().duration(), Duration::from_secs(3));
        let g2 = s.generation();
        assert_ne!(g1, g2);
        assert_eq!(s.on_tick(g1, photo_ctx(), now), SlideshowTick::Inactive);
        assert_eq!(s.on_tick(g2, photo_ctx(), now), SlideshowTick::Advance);

        assert!(!s.set_interval(SlideshowInterval::Sec3));
        assert_eq!(s.generation(), g2);

        assert!(s.set_interval(SlideshowInterval::Sec10));
        assert_eq!(s.interval().secs(), 10);
        assert_eq!(SlideshowInterval::Sec10.next(), SlideshowInterval::Sec3);

        assert!(!s.toggle());
        assert!(!s.is_active());
        assert!(!s.stop());
    }

    #[test]
    fn every_ready_photo_gets_a_full_interval_without_changing_the_timer_scope() {
        let mut s = SlideshowState::new();
        s.toggle();
        let g = s.generation();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let tick = |s: &mut SlideshowState, ms| s.on_tick(g, photo_ctx(), at(ms));

        // A manual turn finished a fraction before the old five-second tick.
        s.photo_ready(at(4800));
        assert_eq!(
            tick(&mut s, 5000),
            SlideshowTick::Hold(Duration::from_millis(4800))
        );
        // The user advanced again while that shorter timer was running.
        s.photo_ready(at(7300));
        assert_eq!(
            tick(&mut s, 9800),
            SlideshowTick::Hold(Duration::from_millis(2500))
        );
        assert_eq!(tick(&mut s, 12300), SlideshowTick::Advance);
        assert_eq!(s.generation(), g);

        // A stop and restart must not inherit the previous slide's deadline.
        s.photo_ready(at(13000));
        assert!(s.stop());
        assert!(s.toggle());
        assert_eq!(tick(&mut s, 13100), SlideshowTick::Inactive);
        assert_eq!(
            s.on_tick(s.generation(), photo_ctx(), at(13100)),
            SlideshowTick::Advance
        );
    }

    #[test]
    fn remaining_time_follows_the_selected_slideshow_interval() {
        for &interval in SlideshowInterval::ALL {
            let mut s = SlideshowState::new();
            s.set_interval(interval);
            s.toggle();
            let ready = Instant::now();
            s.photo_ready(ready);
            let generation = s.generation();
            let end = ready + interval.duration();
            let last_ms = Duration::from_millis(1);
            assert_eq!(
                s.on_tick(generation, photo_ctx(), end - last_ms),
                SlideshowTick::Hold(last_ms)
            );
            assert_eq!(
                s.on_tick(generation, photo_ctx(), end),
                SlideshowTick::Advance
            );
        }
    }

    #[test]
    fn slideshow_pauses_on_zoom_overlay_pending_and_stops_on_non_photo() {
        let now = Instant::now();
        let mut s = SlideshowState::new();
        s.toggle();
        let g = s.generation();

        let zoomed = SlideshowContext {
            zoomed_or_panned: true,
            ..photo_ctx()
        };
        assert_eq!(
            s.on_tick(g, zoomed, now),
            SlideshowTick::Hold(Duration::from_secs(5))
        );
        assert!(s.is_active());

        let overlay = SlideshowContext {
            overlay_open: true,
            ..photo_ctx()
        };
        assert_eq!(
            s.on_tick(g, overlay, now),
            SlideshowTick::Hold(Duration::from_secs(5))
        );
        assert!(s.is_active());

        let pending = SlideshowContext {
            load_pending: true,
            ..photo_ctx()
        };
        assert_eq!(
            s.on_tick(g, pending, now),
            SlideshowTick::Hold(Duration::from_secs(5))
        );
        assert!(s.is_active());

        // Switching to video (or idle) stops the slideshow automatically.
        let video = SlideshowContext {
            media_kind: Some(Kind::Video),
            ..photo_ctx()
        };
        assert_eq!(s.on_tick(g, video, now), SlideshowTick::StopNonPhoto);
        assert!(!s.is_active());

        s.toggle();
        let g_idle = s.generation();
        let idle = SlideshowContext {
            media_kind: None,
            ..photo_ctx()
        };
        assert_eq!(s.on_tick(g_idle, idle, now), SlideshowTick::StopNonPhoto);
        assert!(!s.is_active());
    }
}
