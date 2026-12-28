//! Pure, thread-free photo slideshow state machine (`3s` / `5s` / `10s` intervals)
//! with automatic pause guards on zoom/pan, blocking overlays, or non-photo media.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
pub use iris_core::settings::SlideshowInterval;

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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlideshowState {
    active: bool,
    interval: SlideshowInterval,
    generation: u64,
    ready_at: Option<Instant>,
    shuffled: bool,
    album: Arc<Vec<MediaUri>>,
    last_draw: Option<usize>,
    remaining: Vec<usize>,
    unreadable: HashSet<MediaUri>,
}

impl SlideshowState {
    pub fn new() -> Self {
        Self::with_preferences(SlideshowInterval::Sec5, false)
    }

    pub fn with_preferences(interval: SlideshowInterval, shuffled: bool) -> Self {
        Self {
            interval,
            shuffled,
            ..Self::default()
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
        self.reset_round();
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
        self.reset_round();
        self.ready_at = None;
        self.generation = self.generation.wrapping_add(1);
        true
    }

    pub fn shuffled(&self) -> bool {
        self.shuffled
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffled = !self.shuffled;
        self.reset_round();
    }

    fn reset_round(&mut self) {
        self.album = Arc::default();
        self.last_draw = None;
        self.remaining.clear();
        self.unreadable.clear();
    }

    /// Use the queue's Fisher-Yates implementation without reordering the
    /// visible queue. A manual turn consumes that item in the current round.
    pub(crate) fn shuffled_target(
        &mut self,
        photos: &Arc<Vec<MediaUri>>,
        current: &MediaUri,
    ) -> Option<MediaUri> {
        if photos.is_empty() || (photos.len() == 1 && &photos[0] == current) {
            return None;
        }
        // A rebuilt but equal album keeps its round. Adopt the new snapshot
        // so a normal tick compares neither the list nor the remaining slots.
        let changed = if Arc::ptr_eq(&self.album, photos) {
            false
        } else {
            std::mem::replace(&mut self.album, Arc::clone(photos)) != *photos
        };
        let current = if let Some(index) = self.last_draw.take()
            && !changed
            && &photos[index] == current
        {
            Some(index)
        } else {
            let index = photos.iter().position(|p| p == current);
            if !changed {
                self.remaining.retain(|i| Some(*i) != index);
            }
            index
        };
        if changed || self.remaining.is_empty() {
            let seed = RandomState::new().hash_one(self.generation);
            self.remaining =
                iris_core::catalog::build_shuffle_round(photos.len(), seed, current, -1);
            if changed {
                self.remaining.retain(|i| Some(*i) != current);
            }
        }
        // A new permutation may start with a file that just failed at the
        // end of the previous round. Keep it for after a successful frame;
        // a repeated failure is not proof that the whole album is unreadable.
        let slot = self
            .remaining
            .iter()
            .rposition(|&i| Some(i) != current && !self.unreadable.contains(&photos[i]))?;
        let index = self.remaining.swap_remove(slot);
        self.last_draw = Some(index);
        Some(photos[index].clone())
    }

    /// Ordered playback stops at the first repeat. Shuffling also uses this
    /// set when drawing a candidate. A good frame clears the failed run.
    pub(crate) fn can_advance_to(
        &mut self,
        failed: Option<&MediaUri>,
        target: Option<&MediaUri>,
    ) -> bool {
        if let Some(uri) = failed {
            self.unreadable.insert(uri.clone());
        } else {
            self.unreadable.clear();
        }
        target.is_none_or(|p| !self.unreadable.contains(p))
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
            self.unreadable.clear();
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
    use std::sync::Arc;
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
    fn shuffled_rounds_consume_the_open_photo_and_do_not_repeat_at_wrap() {
        use std::collections::HashSet;
        use std::path::PathBuf;
        let photos = ["a.png", "b.jpg", "c.webp", "d.gif"]
            .map(|name| super::MediaUri::Local(PathBuf::from(name)));
        let photos = Arc::new(photos.to_vec());
        let mut slides = SlideshowState::new();
        slides.toggle_shuffle();
        slides.toggle();
        let mut current = photos[1].clone();
        let mut seen = HashSet::from([current.clone()]);
        for _ in 1..photos.len() {
            current = slides.shuffled_target(&photos, &current).unwrap();
            assert!(seen.insert(current.clone()));
        }
        let boundary = current.clone();
        seen.clear();
        for _ in 0..photos.len() {
            let next = slides.shuffled_target(&photos, &current).unwrap();
            if seen.is_empty() {
                assert_ne!(next, boundary);
            }
            assert!(seen.insert(next.clone()));
            current = next;
        }
        // A new allocation with the same order keeps the round. Manually
        // picking the last unseen photo consumes it and starts the next round.
        let photos = Arc::new(photos.as_ref().clone());
        for _ in 0..photos.len() - 1 {
            current = slides.shuffled_target(&photos, &current).unwrap();
        }
        assert!(Arc::ptr_eq(&slides.album, &photos));
        let manual = &photos[slides.remaining[0]];
        assert_ne!(&slides.shuffled_target(&photos, manual).unwrap(), manual);
        assert_eq!(slides.remaining.len(), photos.len() - 1);
        assert!(slides.shuffled_target(&Arc::default(), &current).is_none());
        assert!(
            slides
                .shuffled_target(&Arc::new(photos[1..2].to_vec()), &photos[1])
                .is_none()
        );
        assert_eq!(
            slides.shuffled_target(&Arc::new(photos[1..3].to_vec()), &photos[2]),
            Some(photos[1].clone())
        );
        slides.stop();
        assert!(slides.album.is_empty());
        assert!(slides.remaining.is_empty());
    }

    #[test]
    fn shuffle_skips_failed_candidates_until_a_frame_is_displayed() {
        use std::path::PathBuf;
        let photos = ["good.png", "bad-a.png", "bad-b.png"]
            .map(|name| super::MediaUri::Local(PathBuf::from(name)));
        let photos = Arc::new(photos.to_vec());
        let mut slides = SlideshowState::new();
        slides.toggle_shuffle();
        slides.toggle();
        // At the round boundary the new draw can lead with the first bad
        // photo, even though it avoids the one currently selected.
        slides.album = photos.clone();
        slides.remaining = vec![0, 1];
        assert!(slides.can_advance_to(Some(&photos[1]), Some(&photos[2])));
        let next = slides.shuffled_target(&photos, &photos[2]);
        assert_eq!(next.as_ref(), Some(&photos[0]));
        assert!(slides.can_advance_to(Some(&photos[2]), next.as_ref()));
        slides.photo_ready(Instant::now());
        assert_eq!(
            slides.shuffled_target(&photos, &photos[0]),
            Some(photos[1].clone())
        );
    }

    #[test]
    fn shuffled_all_bad_album_stops_at_the_round_boundary() {
        use std::path::PathBuf;
        let photos =
            ["a.png", "b.png", "c.png"].map(|name| super::MediaUri::Local(PathBuf::from(name)));
        let photos = Arc::new(photos.to_vec());
        let mut slides = SlideshowState::new();
        slides.toggle_shuffle();
        slides.toggle();
        let mut current = photos[0].clone();
        for _ in 1..photos.len() {
            let next = slides.shuffled_target(&photos, &current).unwrap();
            assert!(slides.can_advance_to(Some(&current), Some(&next)));
            current = next;
        }
        assert_eq!(slides.shuffled_target(&photos, &current), None);
    }

    #[test]
    fn a_folder_of_bad_photos_stops_before_retrying_the_first_one() {
        use std::path::PathBuf;
        let mut slides = SlideshowState::new();
        let a = super::MediaUri::Local(PathBuf::from("a"));
        let b = super::MediaUri::Local(PathBuf::from("b"));
        assert!(slides.can_advance_to(Some(&a), Some(&b)));
        assert!(!slides.can_advance_to(Some(&b), Some(&a)));
        assert!(slides.can_advance_to(None, Some(&a)));
        assert!(slides.can_advance_to(Some(&b), Some(&a)));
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
