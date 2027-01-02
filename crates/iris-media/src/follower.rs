//! A silent secondary video can decode ahead of a running master. Each seek
//! or new pairing starts a fresh segment. Arrival order and pixel contents
//! never determine the playback clock.
use crate::{Frame, Update};
use iris_core::LoadId;
use std::{collections::VecDeque, time::Duration};

/// Cover a scheduling stall before starting the master. This is a fixed
/// startup budget, independent of the secondary decoder's progress.
pub const FOLLOWER_PREROLL: Duration = Duration::from_millis(200);

// 200 ms at 60 Hz. Retain only software output, never native surface leases.
const CAPACITY: usize = 12;

/// A position notification can precede or trail the picture, and may
/// cover several renders. Anchor a continuous segment at confirmed resume.
/// The renderer schedules each actual picture, including after VO drops.
#[derive(Default)]
pub(super) struct FrameClock {
    anchor: Option<(i64, Duration)>,
    last: Option<Duration>,
}

impl FrameClock {
    pub(super) fn resume(now_ns: i64, position: Duration) -> Self {
        Self {
            anchor: Some((now_ns, position)),
            last: Some(position),
        }
    }

    pub(super) fn stamp(&mut self, update: &mut Update, target_ns: Option<i64>) {
        let Some(position) = &mut update.frame_position else {
            return;
        };
        let Some(target) = target_ns else {
            // Repainting the same buffer must not advance it to a newer clock.
            if let Some(last) = self.last {
                *position = last;
            }
            return;
        };
        if target <= 0 {
            self.anchor = None;
        } else if let Some(time) = self.project(target, update.state.speed_percent) {
            *position = time;
        } else {
            // After a seek, rate change or timer reset, the first timed frame
            // establishes the new mapping from its observed media position.
            self.anchor = Some((target, *position));
        }
        self.last = Some(*position);
    }

    fn project(&self, target_ns: i64, speed_percent: u16) -> Option<Duration> {
        let (start_ns, origin) = self.anchor?;
        let elapsed_ns = u128::try_from(target_ns.checked_sub(start_ns)?).ok()?;
        let media_ns = elapsed_ns * u128::from(speed_percent) / 100;
        // Resolve independently scheduled streams on the same millisecond grid.
        // Always project from the anchor, so rounding never accumulates.
        let ns_per_ms = Duration::from_millis(1).as_nanos();
        let ms = (media_ns + ns_per_ms / 2) / ns_per_ms;
        origin.checked_add(Duration::from_millis(ms.try_into().ok()?))
    }
}

impl Update {
    // A coalesced wakeup may cover several renders. Preserve their original
    // times even if a clock-only update came between them. Leave any evicted
    // image in the old delivery so its buffer is freed outside the slot lock.
    pub(super) fn retain_follower_frames(&mut self, previous: &mut Self) {
        self.earlier = std::mem::take(&mut previous.earlier);
        if self.frame.is_some()
            && let Some(time) = previous.frame_position
            && let Some(frame) = previous.frame.take()
        {
            if self.earlier.len() == CAPACITY - 1 {
                previous.frame = self.earlier.pop_front().map(|(_, frame)| frame);
            }
            self.earlier.push_back((time, frame));
        }
    }

    /// Media positions and pictures in delivery order, including bursts.
    pub fn pictures(&self) -> impl Iterator<Item = (Duration, &Frame)> {
        self.earlier
            .iter()
            .map(|(time, frame)| (*time, frame))
            .chain(self.frame_position.zip(self.frame.as_ref()))
    }
}

pub struct FollowerFrames {
    owner: LoadId,
    master: Duration,
    source: Duration,
    presented: Option<Duration>,
    frames: VecDeque<(Duration, Frame)>,
}

impl FollowerFrames {
    /// The two starting positions denote the same instant, including any
    /// source offset. Drop this buffer on a seek, pause or load change.
    pub fn new(owner: LoadId, master: Duration, source: Duration) -> Self {
        Self {
            owner,
            master,
            source,
            presented: None,
            frames: VecDeque::new(),
        }
    }

    /// Only take the picture. The caller still processes clock and receipts.
    pub fn observe(&mut self, update: &mut Update) {
        let Some(position) = update.frame_position else {
            return;
        };
        if update.id != self.owner || !matches!(update.frame, Some(Frame::Bgra { .. })) {
            return;
        }
        let Some(frame) = update.frame.take() else {
            return;
        };
        update.frame_position = None;
        for (earlier, image) in update.earlier.drain(..) {
            self.enqueue(earlier, image);
        }
        self.enqueue(position, frame);
    }

    fn enqueue(&mut self, position: Duration, frame: Frame) {
        if self.presented.is_some_and(|last| position <= last) {
            return;
        }
        if let Some((last, previous)) = self.frames.back_mut() {
            if position < *last {
                return;
            }
            if position == *last {
                *previous = frame;
                return;
            }
        }
        if self.frames.len() == CAPACITY {
            self.frames.pop_front();
        }
        self.frames.push_back((position, frame));
    }

    /// Advance from the last presentation, not the decoder's read-ahead
    /// position. A confirmed speed change applies even to buffered frames.
    /// No new picture leaves the previous one subject to the same drift check.
    pub fn take_due(
        &mut self,
        master: Duration,
        master_speed: u16,
        follower_speed: u16,
    ) -> Option<Frame> {
        if master_speed == 0 || follower_speed == 0 {
            return None;
        }
        let delta = master.checked_sub(self.master)?;
        let nanos = delta.as_nanos() * u128::from(follower_speed) / u128::from(master_speed);
        self.source = self
            .source
            .checked_add(Duration::from_nanos(nanos.try_into().ok()?))?;
        self.master = master;
        let mut latest = None;
        while self
            .frames
            .front()
            .is_some_and(|(position, _)| *position <= self.source)
        {
            latest = self.frames.pop_front();
        }
        let (position, frame) = latest?;
        self.presented = Some(position);
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::Session;

    fn picture(owner: LoadId, ms: u64, tag: u8) -> Update {
        let mut update = Update::empty(owner);
        update.frame = Some(Frame::Bgra {
            width: 1,
            height: 1,
            bgra: vec![tag, 0, 0, 255],
        });
        update.frame_position = Some(Duration::from_millis(ms));
        // A newer state-only update need not describe the retained image.
        update.state.position = Duration::from_millis(ms + 150);
        update
    }

    fn tag(frame: Option<Frame>) -> Option<u8> {
        match frame {
            Some(Frame::Bgra { bgra, .. }) => Some(bgra[0]),
            _ => None,
        }
    }

    #[test]
    fn a_late_master_clock_does_not_repeat_the_previous_deadline() {
        let id = Session::default().begin().unwrap();
        let ms = Duration::from_millis;
        let mut clock = FrameClock::resume(1_000_000_000, ms(800));
        let mut queue = FollowerFrames::new(id, ms(800), ms(1200));
        queue.observe(&mut picture(id, 1350, 1));
        queue.observe(&mut picture(id, 1400, 2));
        let mut master = picture(id, 960, 0);
        master.state.position = ms(960);
        clock.stamp(&mut master, Some(1_160_000_000));
        assert_eq!(
            tag(queue.take_due(master.frame_position.unwrap(), 100, 100)),
            Some(1)
        );
        clock.stamp(&mut master, Some(1_240_000_000));
        assert_eq!(master.state.position, ms(960));
        assert_eq!(master.frame_position, Some(ms(1040)));
        assert_eq!(
            tag(queue.take_due(master.frame_position.unwrap(), 100, 100)),
            Some(2)
        );
    }

    #[test]
    fn adjacent_pictures_sharing_a_clock_notification_keep_distinct_deadlines() {
        let id = Session::default().begin().unwrap();
        let ms = Duration::from_millis;
        let mut clock = FrameClock::resume(5_000_000_000, ms(1200));
        let mut queue = FollowerFrames::new(id, ms(800), ms(1200));
        for (target, tag) in [(5_100_000_200, 1), (5_149_999_800, 2)] {
            let mut update = picture(id, 1350, tag);
            update.state.position = ms(1350);
            clock.stamp(&mut update, Some(target));
            queue.observe(&mut update);
        }
        assert_eq!(tag(queue.take_due(ms(920), 100, 100)), Some(1));
        assert_eq!(tag(queue.take_due(ms(960), 100, 100)), Some(2));
    }

    #[test]
    fn redraws_and_clock_only_updates_do_not_move_a_picture_across_segments() {
        let id = Session::default().begin().unwrap();
        let ms = Duration::from_millis;
        let mut clock = FrameClock::resume(1_000_000_000, ms(200));
        let mut image = picture(id, 200, 1);
        image.state.speed_percent = 200;
        clock.stamp(&mut image, Some(1_025_000_000));
        assert_eq!(image.frame_position, Some(ms(250)));
        let mut tick = Update::empty(id);
        clock.stamp(&mut tick, None);
        assert!(tick.frame_position.is_none());
        let mut redraw = picture(id, 300, 1);
        clock.stamp(&mut redraw, None);
        assert_eq!(redraw.frame_position, Some(ms(250)));

        let mut clock = FrameClock::default();
        let mut after_seek = picture(id, 100, 2);
        clock.stamp(&mut after_seek, Some(2_000_000_000));
        assert_eq!(after_seek.frame_position, Some(ms(100)));
        clock.stamp(&mut after_seek, Some(2_040_000_000));
        assert_eq!(after_seek.frame_position, Some(ms(140)));
        let mut untimed = picture(id, 150, 3);
        clock.stamp(&mut untimed, Some(0));
        assert_eq!(untimed.frame_position, Some(ms(150)));
    }

    #[test]
    fn a_burst_between_wakeups_preserves_the_due_picture_only_for_followers() {
        use crate::{PlaybackInput, Shared, VideoOutput};
        let id = Session::default().begin().unwrap();
        let ms = Duration::from_millis;
        for input in [PlaybackInput::File, PlaybackInput::SilentFollower] {
            let shared = Shared {
                input,
                ..Shared::new(VideoOutput::Software)
            };
            shared.publish(Ok(picture(id, 1250, 1)));
            shared.publish(Ok(picture(id, 1300, 2)));
            shared.publish(Ok(Update::empty(id)));
            shared.publish(Ok(picture(id, 1350, 3)));
            let mut update = shared.take().unwrap().unwrap();
            if matches!(shared.input, PlaybackInput::File) {
                assert_eq!(update.pictures().count(), 1);
                assert_eq!(tag(update.frame), Some(3));
            } else {
                assert_eq!(update.pictures().count(), 3);
                let mut queue = FollowerFrames::new(id, ms(800), ms(1200));
                queue.observe(&mut update);
                assert_eq!(tag(queue.take_due(ms(880), 100, 100)), Some(1));
                assert_eq!(tag(queue.take_due(ms(920), 100, 100)), Some(2));
                assert_eq!(tag(queue.take_due(ms(960), 100, 100)), Some(3));
            }
        }
    }

    #[test]
    fn a_stalled_consumer_cannot_grow_the_delivery_slot_without_bound() {
        let id = Session::default().begin().unwrap();
        let shared = crate::Shared {
            input: crate::PlaybackInput::SilentFollower,
            ..crate::Shared::new(crate::VideoOutput::Software)
        };
        for i in 1..=100 {
            shared.publish(Ok(picture(id, i, i as u8)));
        }
        let update = shared.take().unwrap().unwrap();
        assert_eq!(update.pictures().count(), CAPACITY);
        assert_eq!(
            update.earlier.front().unwrap().0,
            Duration::from_millis(101 - CAPACITY as u64)
        );
        assert_eq!(tag(update.frame), Some(100));
    }

    #[test]
    fn bursts_do_not_show_the_future_or_rewind_the_follower() {
        let id = Session::default().begin().unwrap();
        let ms = Duration::from_millis;
        let mut queue = FollowerFrames::new(id, ms(800), ms(1200));
        queue.observe(&mut picture(id, 1250, 1));
        queue.observe(&mut picture(id, 1300, 2));
        assert_eq!(tag(queue.take_due(ms(840), 100, 100)), None);
        assert_eq!(tag(queue.take_due(ms(880), 100, 100)), Some(1));
        queue.observe(&mut picture(id, 1300, 3));
        queue.observe(&mut picture(id, 1250, 4));
        assert_eq!(tag(queue.take_due(ms(920), 100, 100)), Some(3));
        assert_eq!(tag(queue.take_due(ms(960), 100, 100)), None);
        queue.observe(&mut picture(id, 1250, 5));
        assert_eq!(tag(queue.take_due(ms(1000), 100, 100)), None);
    }

    #[test]
    fn speed_changes_apply_at_the_displayed_position_even_with_read_ahead() {
        let id = Session::default().begin().unwrap();
        let ms = Duration::from_millis;
        let mut queue = FollowerFrames::new(id, ms(800), ms(1200));
        for i in 1..=6 {
            queue.observe(&mut picture(id, 1200 + 50 * i, i as u8));
        }
        assert_eq!(tag(queue.take_due(ms(850), 100, 100)), Some(1));
        assert_eq!(tag(queue.take_due(ms(900), 100, 200)), Some(3));
        assert_eq!(tag(queue.take_due(ms(950), 200, 100)), None);
        assert_eq!(tag(queue.take_due(ms(1000), 200, 100)), Some(4));
        assert!(queue.take_due(ms(900), 100, 100).is_none());
        assert!(queue.take_due(ms(1100), 0, 100).is_none());
        assert_eq!(tag(queue.take_due(ms(1050), 100, 100)), Some(5));
    }

    #[test]
    fn backlog_is_bounded_and_another_load_cannot_supply_pictures() {
        let id = Session::default().begin().unwrap();
        let mut queue = FollowerFrames::new(id, Duration::ZERO, Duration::ZERO);
        let mut other = picture(Session::default().begin().unwrap(), 0, 99);
        queue.observe(&mut other);
        assert!(other.frame.is_some() && queue.frames.is_empty());
        for i in 0..100 {
            queue.observe(&mut picture(id, i, i as u8));
        }
        assert_eq!(queue.frames.len(), CAPACITY);
        assert_eq!(
            tag(queue.take_due(Duration::from_secs(1), 100, 100)),
            Some(99)
        );
        assert!(queue.frames.is_empty());
    }
}
