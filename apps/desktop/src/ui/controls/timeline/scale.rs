//! One mapping for the complete track, the magnified inset and hit testing.
use super::scrub::Scale;
use iris_app::resume::{TimeMarker, Watched};
use std::{ops::Range, time::Duration};

impl Scale {
    pub(super) fn full(duration: Duration) -> Self {
        Self {
            start: Duration::ZERO,
            end: duration,
        }
    }

    pub(super) fn position(self, at: Duration) -> Option<f32> {
        if self.start >= self.end || at < self.start || at > self.end {
            return None;
        }
        Some((at - self.start).div_duration_f64(self.end - self.start) as f32)
    }

    pub(super) fn span(self, span: &Range<Duration>) -> Option<Range<f32>> {
        let left = self.position(span.start.max(self.start))?;
        let right = self.position(span.end.min(self.end))?;
        (left < right).then_some(left..right)
    }
}

pub(super) fn watched_span(duration: Duration, bins: Range<usize>) -> Range<Duration> {
    let at = |index: usize| {
        let ns = duration.as_nanos() * index as u128 / Watched::BINS as u128;
        Duration::new((ns / 1_000_000_000) as u64, (ns % 1_000_000_000) as u32)
    };
    at(bins.start)..at(bins.end)
}

pub(super) fn nearest(
    markers: &[TimeMarker],
    at: Duration,
    full: Duration,
    width: f32,
) -> Option<&TimeMarker> {
    if width < 48. || !width.is_finite() || full.is_zero() || at > full {
        return None;
    }
    let pos = markers.partition_point(|m| Duration::from_millis(m.position_ms) < at);
    let distance = |m: &TimeMarker| Duration::from_millis(m.position_ms).abs_diff(at);
    markers[pos.saturating_sub(1)..(pos + 1).min(markers.len())]
        .iter()
        .min_by_key(|m| distance(m))
        .filter(|m| distance(m).div_duration_f64(full) * f64::from(width) <= 2.)
}

pub(super) fn adjacent(markers: &[TimeMarker], at: Duration, forward: bool) -> Option<&TimeMarker> {
    let millis = at.as_millis();
    let index = if forward {
        markers.partition_point(|m| u128::from(m.position_ms) <= millis)
    } else {
        markers
            .partition_point(|m| u128::from(m.position_ms) < millis)
            .checked_sub(1)?
    };
    markers.get(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_navigation_moves_to_a_distinct_mark_without_wrapping() {
        let marks = [10, 20, 20, 30].map(|t| TimeMarker {
            id: t.to_string(),
            position_ms: t * 1000,
            label: String::new(),
            color: None,
        });
        let s = Duration::from_secs;
        assert_eq!(adjacent(&marks, s(20), true), Some(&marks[3]));
        assert_eq!(adjacent(&marks, s(20), false), Some(&marks[0]));
        assert!(adjacent(&marks, s(10), false).is_none());
        assert!(adjacent(&marks, s(30), true).is_none());
    }

    #[test]
    fn local_scale_clips_at_real_edges_and_keeps_cache_holes() {
        let s = Duration::from_secs;
        let scale = Scale {
            start: s(30),
            end: s(60),
        };
        assert_eq!(scale.position(s(45)), Some(0.5));
        assert_eq!(scale.span(&(s(12)..s(36))), Some(0.0..0.2));
        assert_eq!(scale.span(&(s(54)..s(84))), Some(0.8..1.0));
        assert_eq!(scale.span(&(s(24)..s(30))), None);
        assert_eq!(scale.span(&(s(60)..s(82))), None);
        assert_eq!(scale.span(&(s(48)..s(40))), None);
        assert_eq!(Scale::full(Duration::ZERO).position(s(0)), None);
    }

    #[test]
    fn watched_bins_share_the_same_endpoints_even_on_long_movies() {
        let mut watched = Watched::default();
        let s = Duration::from_secs;
        watched.mark(s(0), s(15), s(60));
        watched.mark(s(45), s(60), s(60));
        let spans: Vec<_> = watched
            .ranges()
            .into_iter()
            .map(|r| watched_span(s(60), r))
            .collect();
        assert_eq!(spans, [s(0)..s(15), s(45)..s(60)]);
        assert_eq!(
            watched_span(Duration::MAX, 0..Watched::BINS),
            Duration::ZERO..Duration::MAX
        );
    }

    #[test]
    fn only_a_marker_in_the_pointer_hit_area_can_snap_a_click() {
        let s = Duration::from_secs;
        let marks = [10, 20, 30].map(|t| TimeMarker {
            id: t.to_string(),
            position_ms: t * 1000,
            label: String::new(),
            color: None,
        });
        assert_eq!(nearest(&marks, s(9), s(100), 200.), Some(&marks[0]));
        assert_eq!(nearest(&marks, s(20), s(100), 200.), Some(&marks[1]));
        assert_eq!(nearest(&marks, s(31), s(100), 200.), Some(&marks[2]));
        assert_eq!(nearest(&marks, s(33), s(100), 200.), None);
        assert_eq!(nearest(&marks, s(20), s(100), 10.), None);
        assert_eq!(nearest(&[], s(20), s(100), 200.), None);
    }
}
