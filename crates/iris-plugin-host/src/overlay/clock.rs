use std::time::Instant;
/// Interpolate the host playback clock between native position notifications.
pub(crate) struct OverlayClock {
    position: f64,
    offset: f64,
    anchor: Instant,
    speed: f64,
    paused: bool,
    duration: Option<f64>,
}
impl Default for OverlayClock {
    fn default() -> Self {
        Self {
            position: 0.,
            offset: 0.,
            anchor: Instant::now(),
            speed: 1.,
            paused: true,
            duration: None,
        }
    }
}
impl OverlayClock {
    pub(crate) fn update(
        &mut self,
        position: f64,
        speed: f64,
        paused: bool,
        buffering: bool,
        duration: f64,
        now: Instant,
    ) {
        let position = if position.is_finite() {
            position.max(0.)
        } else {
            0.
        };
        let speed = if speed.is_finite() {
            speed.clamp(0.05, 16.)
        } else {
            1.
        };
        let paused = paused || buffering;
        // PTS notifications arrive on video frames, independently of display refresh.
        // Keep the current visual position and repay at most 100 ms of jitter over
        // one second (at most 10% rate change). Discontinuities snap immediately.
        let offset = self.position_secs(now) - position;
        self.offset =
            if !paused && !self.paused && speed == self.speed && offset.abs() <= speed * 0.1 {
                offset
            } else {
                0.
            };
        self.position = position;
        self.speed = speed;
        self.paused = paused;
        self.anchor = now;
        self.duration = (duration.is_finite() && duration > 0.).then_some(duration);
    }
    pub(crate) fn seek(&mut self) {
        // The next native position is a new anchor, even for sub-frame seeks.
        self.paused = true;
        self.offset = 0.;
    }

    fn position_secs(&self, now: Instant) -> f64 {
        let elapsed = if self.paused {
            0.
        } else {
            now.saturating_duration_since(self.anchor).as_secs_f64()
        };
        let position = self.position + elapsed * self.speed + self.offset * (1. - elapsed).max(0.);
        self.duration.map_or(position, |end| position.min(end))
    }

    pub(crate) fn position_ms(&self, now: Instant) -> u64 {
        timeline_ms(self.position_secs(now))
    }
    fn duration_ms(&self) -> Option<u64> {
        self.duration.map(timeline_ms)
    }
    pub(crate) fn effectively_paused(&self, now: Instant) -> bool {
        self.paused
            || self
                .duration_ms()
                .is_some_and(|end| self.position_ms(now) >= end)
    }
    pub(crate) fn speed(&self) -> f64 {
        self.speed
    }
}

// Preserve the [start, end) convention even when an integral millisecond
// (e.g. 1001 / 1000 s) multiplies back to slightly less than its original value.
fn timeline_ms(seconds: f64) -> u64 {
    let nearest = (seconds * 1000.).round() as u64;
    if nearest as f64 / 1000. > seconds {
        nearest.saturating_sub(1)
    } else {
        nearest
    }
}
