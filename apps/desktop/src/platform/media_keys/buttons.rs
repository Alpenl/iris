//! SMTC buttons carry no timestamp. Each registration owns one immutable
//! command. Even a retained Windows delegate cannot acquire a later binding.
use super::{Event, Key, Publication};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Weak},
};

pub(super) type SendEvent = Arc<dyn Fn(Event) -> bool + Send + Sync>;

pub(super) struct Button {
    event: Event,
    send: SendEvent,
}

impl Button {
    pub fn bind(state: Publication, send: &SendEvent) -> Option<Arc<Self>> {
        if state.generation == 0 {
            return None;
        }
        let key = if state.playing? {
            Key::Pause
        } else {
            Key::Play
        };
        Some(Arc::new(Self {
            event: Event {
                generation: state.generation,
                key,
            },
            send: Arc::clone(send),
        }))
    }

    pub fn press(input: &Weak<Self>, key: Key) -> bool {
        let Some(button) = input.upgrade().filter(|b| b.event.key == key) else {
            return false;
        };
        // No Rust unwind may cross the WinRT delegate boundary.
        catch_unwind(AssertUnwindSafe(|| (button.send)(button.event))).unwrap_or_else(|payload| {
            std::mem::forget(payload);
            false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, sync_channel};

    fn channel() -> (SendEvent, Receiver<Event>) {
        let (tx, rx) = sync_channel(1);
        (Arc::new(move |event| tx.try_send(event).is_ok()), rx)
    }

    fn state(generation: u64, playing: bool) -> Publication {
        Publication {
            generation,
            playing: Some(playing),
        }
    }

    #[test]
    fn old_delegates_cannot_follow_a_new_owner_or_a_fallback_to_the_same_window() {
        let (send, received) = channel();
        let first = Button::bind(state(1, true), &send).unwrap();
        let old = Arc::downgrade(&first);
        assert!(Button::press(&old, Key::Pause));
        drop(first);
        let second = Button::bind(state(2, true), &send).unwrap();
        let other = Arc::downgrade(&second);
        assert!(!Button::press(&old, Key::Pause));
        assert_eq!(received.try_recv().unwrap().generation, 1);
        drop(second);
        let fallback = Button::bind(state(3, true), &send).unwrap();
        for stale in [old, other] {
            assert!(!Button::press(&stale, Key::Pause));
        }
        let current = Arc::downgrade(&fallback);
        assert!(Button::press(&current, Key::Pause));
        assert_eq!(received.try_recv().unwrap().generation, 3);
        drop(fallback);
        assert!(!Button::press(&current, Key::Pause));
    }

    #[test]
    fn only_the_applicable_button_can_fill_the_one_event_queue() {
        let (send, received) = channel();
        for (playing, expected, redundant) in [
            (true, Key::Pause, Key::Play),
            (false, Key::Play, Key::Pause),
        ] {
            let current = Button::bind(state(5, playing), &send).unwrap();
            let delegate = Arc::downgrade(&current);
            assert!(!Button::press(&delegate, redundant));
            assert!(!Button::press(&delegate, Key::Toggle));
            assert!(Button::press(&delegate, expected));
            assert!(!Button::press(&delegate, expected));
            assert_eq!(
                received.try_recv().unwrap(),
                Event {
                    generation: 5,
                    key: expected
                }
            );
        }
    }

    #[test]
    fn no_target_or_an_unconfirmed_toggle_cannot_enable_buttons() {
        let (send, _) = channel();
        assert!(Button::bind(state(0, true), &send).is_none());
        assert!(Button::bind(state(0, false), &send).is_none());
        assert!(
            Button::bind(
                Publication {
                    generation: 7,
                    playing: None
                },
                &send
            )
            .is_none()
        );
    }
}
