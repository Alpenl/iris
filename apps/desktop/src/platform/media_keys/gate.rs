//! The system can deliver one command to the process more than once. Keep
//! the original timestamp across target changes and close the gate before
//! unregistering callbacks. This path never enters GPUI or waits for a lock.
use super::{Event, Key};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(super) struct Gate {
    generation: AtomicU64,
    last: AtomicU64,
}

impl Gate {
    pub fn bind(&self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }
    pub fn capture(&self, key: Key, time: impl FnOnce() -> f64) -> Option<Event> {
        let generation = self.generation.load(Ordering::Acquire);
        let timestamp = time();
        if !timestamp.is_finite() || timestamp <= 0. {
            return None;
        }
        let stamp = timestamp.to_bits();
        // Positive finite doubles have the same ordering as their bit
        // patterns. One native press can arrive on more than one selector.
        // Consume events delivered during shutdown too. A duplicate of one
        // of those events must never be forwarded after a subsequent bind.
        if self.last.fetch_max(stamp, Ordering::AcqRel) >= stamp || generation == 0 {
            return None;
        }
        (self.generation.load(Ordering::Acquire) == generation).then_some(Event { generation, key })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_delivery_does_not_resume_what_the_first_press_paused() {
        let gate = Gate::default();
        gate.bind(5);
        assert_eq!(
            gate.capture(Key::Pause, || 20.),
            Some(Event {
                generation: 5,
                key: Key::Pause
            })
        );
        assert_eq!(gate.capture(Key::Toggle, || 20.), None);
        gate.bind(6);
        assert_eq!(gate.capture(Key::Toggle, || 20.), None);
        assert_eq!(gate.capture(Key::Play, || 19.9), None);
        assert_eq!(
            gate.capture(Key::Play, || 20.001),
            Some(Event {
                generation: 6,
                key: Key::Play
            })
        );
    }

    #[test]
    fn switching_targets_during_the_callback_cannot_redirect_an_event() {
        let gate = Gate::default();
        gate.bind(3);
        let changing = gate.capture(Key::Toggle, || {
            gate.bind(4);
            10.
        });
        assert_eq!(changing, None);
        assert_eq!(gate.capture(Key::Toggle, || 10.), None);
        assert_eq!(
            gate.capture(Key::Play, || 11.),
            Some(Event {
                generation: 4,
                key: Key::Play
            })
        );
        let closing = gate.capture(Key::Pause, || {
            gate.bind(0);
            12.
        });
        assert_eq!(closing, None);
    }

    #[test]
    fn release_stops_pending_callbacks_without_accepting_invalid_times() {
        let gate = Gate::default();
        assert_eq!(gate.capture(Key::Play, || 0.01), None);
        gate.bind(4);
        for bad in [f64::NAN, f64::NEG_INFINITY, f64::INFINITY, 0., -1.] {
            assert_eq!(gate.capture(Key::Pause, || bad), None);
        }
        let pending = gate.capture(Key::Toggle, || 3.).unwrap();
        gate.bind(0);
        assert_eq!(gate.capture(Key::Play, || 4.), None);
        gate.bind(7);
        assert_eq!(gate.capture(Key::Toggle, || 4.), None);
        let next = gate.capture(Key::Toggle, || 5.).unwrap();
        assert_ne!(next.generation, pending.generation);
    }
}
