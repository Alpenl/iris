//! Optional timeline data. Unsupported properties must never prevent playback.
use iris_mpv::{Format, Mpv, Value};
use std::{ops::Range, sync::Arc, time::Duration};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TimelineInfo {
    /// Ordered as reported by the demuxer. The first chapter need not start at zero.
    pub chapters: Arc<[Duration]>,
    /// Only ranges the demuxer says can be sought in its current cache.
    pub buffered: Arc<[Range<Duration>]>,
}

pub(super) fn register(client: &Mpv) {
    let _ = client.observe_property(0x140, "chapter-list", Format::Timeline);
    let _ = client.observe_property(0x141, "demuxer-cache-state", Format::Timeline);
}

#[derive(Default)]
pub(super) struct Observed {
    latest: Arc<TimelineInfo>,
    dirty: bool,
}

impl Observed {
    pub(super) fn property(&mut self, name: &str, value: Value) {
        match (name, value) {
            ("chapter-list", value) => {
                let times = match value {
                    Value::Chapters(t) => t,
                    _ => vec![],
                };
                if self.latest.chapters.as_ref() != times {
                    Arc::make_mut(&mut self.latest).chapters = times.into();
                    self.dirty = true;
                }
            }
            ("demuxer-cache-state", value) => {
                let ranges = match value {
                    Value::SeekableRanges(r) => r,
                    _ => vec![],
                };
                if self.latest.buffered.as_ref() != ranges {
                    Arc::make_mut(&mut self.latest).buffered = ranges.into();
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    pub(super) fn changed(&self) -> bool {
        self.dirty
    }

    pub(super) fn snapshot(&mut self) -> Option<Arc<TimelineInfo>> {
        self.dirty = false;
        (!self.latest.chapters.is_empty() || !self.latest.buffered.is_empty())
            .then(|| self.latest.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_maps_clear_old_data_without_mutating_pending_updates() {
        let mut input = Observed::default();
        let at = Duration::from_millis(1500);
        let range = at..Duration::from_secs(4);
        assert_eq!(input.snapshot(), None);
        input.property("chapter-list", Value::Chapters(vec![at]));
        assert!(input.changed());
        let first = input.snapshot().unwrap();
        input.property("chapter-list", Value::Chapters(vec![at]));
        assert!(!input.changed());
        input.property(
            "demuxer-cache-state",
            Value::SeekableRanges(vec![range.clone()]),
        );
        let next = input.snapshot().unwrap();
        assert!(Arc::ptr_eq(&first.chapters, &next.chapters));
        assert!(first.buffered.is_empty());
        input.property("chapter-list", Value::None);
        assert!(input.snapshot().unwrap().chapters.is_empty());
        input.property("demuxer-cache-state", Value::None);
        assert!(input.snapshot().is_none());
        assert_eq!(next.buffered.as_ref(), &[range]);
    }
}
