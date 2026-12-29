use std::time::Duration;

/// Display-only, local to the observed load. Zero precedes its first chapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chapter {
    pub ordinal: usize,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AbLoop {
    #[default]
    Off,
    Start(Duration),
    Range {
        start: Duration,
        end: Duration,
    },
}

impl AbLoop {
    /// Use a settled media position. A second mark may precede the first.
    /// Once both points exist, only the explicit clear action removes them.
    pub fn mark(self, position: Duration, duration: Duration) -> Option<Self> {
        if duration.is_zero() || position > duration {
            return None;
        }
        let anchor = match self {
            Self::Off => return Some(Self::Start(position)),
            Self::Start(start) if start <= duration => start,
            Self::Range { start, end } if start < end && end <= duration => {
                if position.abs_diff(start) <= position.abs_diff(end) {
                    end
                } else {
                    start
                }
            }
            _ => return None,
        };
        (position != anchor).then_some(Self::Range {
            start: position.min(anchor),
            end: position.max(anchor),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marking_backwards_orders_the_pair_and_a_third_mark_moves_only_the_nearer_end() {
        let t = Duration::from_secs;
        let mark = |range: AbLoop, at| range.mark(t(at), t(60));
        let first = mark(AbLoop::Off, 20).unwrap();
        assert_eq!(first, AbLoop::Start(t(20)));
        assert_eq!(mark(first, 20), None);
        let pair = |a, b| AbLoop::Range {
            start: t(a),
            end: t(b),
        };
        let both = mark(first, 4).unwrap();
        assert_eq!(both, pair(4, 20));
        assert_eq!(mark(both, 7), Some(pair(7, 20)));
        assert_eq!(mark(both, 12), Some(pair(12, 20)));
        assert_eq!(mark(both, 19), Some(pair(4, 19)));
        assert_eq!(mark(both, 60), Some(pair(4, 60)));
        assert_eq!(mark(both, 0), Some(pair(0, 20)));
        assert_eq!(mark(both, 61), None);
        assert_eq!(mark(pair(22, 22), 1), None);
        assert_eq!(mark(pair(22, 21), 1), None);
        assert_eq!(mark(pair(10, 99), 50), None);
        assert_eq!(mark(AbLoop::Start(t(61)), 20), None);
        assert_eq!(AbLoop::Off.mark(t(0), t(0)), None);
    }
}
