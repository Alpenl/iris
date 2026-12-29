//! Source PTS are never inferred from a frame number or the playback speed.
use std::ops::Range;

/// One tick represents numerator/denominator seconds on the original stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceClock {
    pub zero_pts: i64,
    pub numerator: u32,
    pub denominator: u32,
}

impl SourceClock {
    /// SubRip already stores elapsed milliseconds. A published cue is
    /// independent of the cursor and playback speed of its producing job.
    pub fn subrip_interval(pts: Range<i64>, duration_ms: u64) -> Option<Range<u64>> {
        Self {
            zero_pts: 0,
            numerator: 1,
            denominator: 1000,
        }
        .interval(pts.start, pts, duration_ms, None)
    }

    /// Floor both ends of each half-open interval using the same origin.
    /// Adjacent boundaries therefore stay identical across a restart.
    pub(super) fn position(self, pts: i64) -> Option<u64> {
        if self.numerator == 0 || self.denominator == 0 || pts < self.zero_pts {
            return None;
        }
        let ticks = i128::from(pts) - i128::from(self.zero_pts);
        u64::try_from(ticks * 1000 * i128::from(self.numerator) / i128::from(self.denominator)).ok()
    }

    pub(super) fn interval(
        self,
        cursor: i64,
        pts: Range<i64>,
        duration_ms: u64,
        pcm: Option<(usize, u32)>,
    ) -> Option<Range<u64>> {
        if cursor != pts.start || pts.is_empty() {
            return None;
        }
        let start = self.position(pts.start)?;
        let end = self.position(pts.end)?;
        // Validate against the original ticks before flooring to milliseconds.
        // Even a single sample past EOF is not part of the source.
        if start >= end
            || u128::from(pts.end.abs_diff(self.zero_pts)) * 1000 * u128::from(self.numerator)
                > u128::from(duration_ms) * u128::from(self.denominator)
        {
            return None;
        }
        if let Some((samples, rate)) = pcm {
            let ticks = u128::from(pts.end.abs_diff(pts.start));
            if samples == 0
                || rate == 0
                || ticks * u128::from(self.numerator) * u128::from(rate)
                    != samples as u128 * u128::from(self.denominator)
            {
                return None;
            }
        }
        Some(start..end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOCK: SourceClock = SourceClock {
        zero_pts: 1_500,
        numerator: 1,
        denominator: 1_000,
    };

    #[test]
    fn the_original_pts_and_the_confirmed_pcm_length_must_agree() {
        let packet = |cursor, pts, n| CLOCK.interval(cursor, pts, 6000, Some((n, 16_000)));
        assert_eq!(packet(1500, 1500..1550, 800), Some(0..50));
        assert_eq!(packet(1500, 1500..1550, 799), None);
        assert_eq!(packet(1500, 1501..1551, 800), None);
        assert_eq!(packet(1500, 1499..1549, 800), None);
        assert_eq!(packet(7500, 7500..7550, 800), None);
        assert_eq!(packet(3500, 4500..4550, 800), None);
        assert_eq!(
            CLOCK.interval(3500, 3500..4500, 6000, None),
            Some(2000..3000)
        );
        assert_eq!(packet(4500, 4500..4550, 800), Some(3000..3050));
        let pcm_clock = SourceClock {
            zero_pts: 0,
            numerator: 1,
            denominator: 16_000,
        };
        assert_eq!(
            pcm_clock.interval(0, 0..16_000, 1000, Some((16_000, 16_000))),
            Some(0..1000)
        );
        assert_eq!(
            pcm_clock.interval(0, 0..16_001, 1000, Some((16_001, 16_000))),
            None
        );
    }

    #[test]
    fn fractional_periods_do_not_accumulate_rounding_error() {
        let clock = SourceClock {
            zero_pts: -100,
            numerator: 1001,
            denominator: 30_000,
        };
        assert_eq!(clock.position(-101), None);
        assert_eq!(clock.position(-99), Some(33));
        assert_eq!(clock.position(-70), Some(1001));
        assert_eq!(
            SourceClock {
                denominator: 0,
                ..CLOCK
            }
            .position(1500),
            None
        );
        let overflow = SourceClock {
            zero_pts: i64::MIN,
            numerator: u32::MAX,
            denominator: 1,
        };
        assert_eq!(overflow.position(i64::MAX), None);
    }
}
