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
