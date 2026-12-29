//! A Linux D-Bus object belongs to exactly one selection lifetime. Do not
//! retarget an old object when a previous player wins control again.
use super::{Event, Key, Publication};
use std::sync::{Arc, Mutex};

pub(super) type SendEvent = Arc<dyn Fn(Event) -> bool + Send + Sync>;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Unavailable,
    Busy,
}

struct State {
    publication: Publication,
    online: bool,
}

pub(super) struct Remote {
    state: Mutex<Option<State>>,
    send: SendEvent,
}

impl Remote {
    pub fn new(publication: Publication, send: SendEvent) -> Self {
        Self {
            state: Mutex::new(publication.playing.map(|_| State {
                publication,
                online: false,
            })),
            send,
        }
    }

    pub fn online(&self, online: bool) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        state.online = online;
        true
    }

    pub fn update(&self, publication: Publication) {
        if let Ok(mut guard) = self.state.lock() {
            if publication.playing.is_none() {
                *guard = None;
            } else if let Some(state) = guard.as_mut() {
                state.publication = publication;
            }
        }
    }

    pub fn suspend(&self) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(state) = guard.as_mut()
        {
            state.publication.generation = 0;
        }
    }

    pub fn retire(&self) {
        self.update(Publication {
            generation: 0,
            playing: None,
        });
    }

    pub fn snapshot(&self) -> Option<Publication> {
        let guard = self.state.lock().ok()?;
        guard.as_ref().filter(|s| s.online).map(|s| s.publication)
    }

    pub fn active(&self) -> bool {
        self.snapshot().is_some_and(|s| s.generation != 0)
    }

    pub fn command(&self, key: Key) -> Result<(), Refusal> {
        let state = self
            .snapshot()
            .filter(|s| s.generation != 0)
            .ok_or(Refusal::Unavailable)?;
        if matches!(
            (key, state.playing),
            (Key::Play, Some(true)) | (Key::Pause, Some(false))
        ) {
            return Ok(());
        }
        // Retain the captured generation even if a UI update or window
        // close races the bounded send. No lock crosses the callback.
        let event = Event {
            key,
            generation: state.generation,
        };
        (self.send)(event).then_some(()).ok_or(Refusal::Busy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, sync_channel};

    fn state(generation: u64, playing: bool) -> Publication {
        Publication {
            generation,
            playing: Some(playing),
        }
    }

    fn remote() -> (Remote, Receiver<Event>) {
        let (tx, rx) = sync_channel(1);
        let input = Remote::new(state(7, true), Arc::new(move |e| tx.try_send(e).is_ok()));
        (input, rx)
    }

    #[test]
    fn only_a_live_connection_can_publish_or_consume_keys() {
        let (input, rx) = remote();
        assert_eq!(input.snapshot(), None);
        assert!(!input.active());
        assert_eq!(input.command(Key::Pause), Err(Refusal::Unavailable));
        assert!(input.online(true));
        assert!(input.active());
        assert_eq!(input.command(Key::Play), Ok(()));
        assert!(rx.try_recv().is_err());
        assert_eq!(input.command(Key::Pause), Ok(()));
        assert_eq!(input.command(Key::Toggle), Err(Refusal::Busy));
        assert_eq!(
            rx.try_recv().unwrap(),
            Event {
                key: Key::Pause,
                generation: 7
            }
        );
        assert!(input.online(false));
        assert_eq!(input.snapshot(), None);
        assert_eq!(input.command(Key::Toggle), Err(Refusal::Unavailable));
    }

    #[test]
    fn suspended_toggle_waits_for_the_confirmed_pause() {
        let (input, rx) = remote();
        assert!(input.online(true));
        input.suspend();
        assert!(!input.active());
        assert_eq!(input.command(Key::Toggle), Err(Refusal::Unavailable));
        input.update(state(0, true));
        assert_eq!(input.command(Key::Pause), Err(Refusal::Unavailable));
        input.update(state(9, false));
        assert_eq!(input.command(Key::Pause), Ok(()));
        assert!(rx.try_recv().is_err());
        assert_eq!(input.command(Key::Play), Ok(()));
        assert_eq!(
            rx.try_recv().unwrap(),
            Event {
                key: Key::Play,
                generation: 9
            }
        );
    }

    #[test]
    fn delayed_registration_and_old_objects_cannot_revive_a_retired_target() {
        let (old, rx) = remote();
        assert!(old.online(true));
        assert_eq!(old.command(Key::Toggle), Ok(()));
        old.retire();
        old.update(state(10, false));
        assert!(!old.online(true));
        assert_eq!(old.snapshot(), None);
        assert_eq!(old.command(Key::Play), Err(Refusal::Unavailable));
        let fallback = Remote::new(state(11, true), Arc::clone(&old.send));
        assert!(fallback.online(true));
        assert_eq!(rx.try_recv().unwrap().generation, 7);
        assert_eq!(fallback.command(Key::Toggle), Ok(()));
        assert_eq!(rx.try_recv().unwrap().generation, 11);
    }

    #[test]
    fn a_close_during_dispatch_keeps_the_original_generation_and_never_deadlocks() {
        let (tx, rx) = sync_channel(1);
        let input = Arc::new_cyclic(|weak: &std::sync::Weak<Remote>| {
            let current = weak.clone();
            Remote::new(
                state(17, true),
                Arc::new(move |event| {
                    let current = current.upgrade().unwrap();
                    assert!(current.state.try_lock().is_ok());
                    current.retire();
                    tx.try_send(event).is_ok()
                }),
            )
        });
        assert!(input.online(true));
        assert_eq!(input.command(Key::Toggle), Ok(()));
        assert_eq!(rx.try_recv().unwrap().generation, 17);
        assert!(!input.active());
        assert_eq!(input.command(Key::Toggle), Err(Refusal::Unavailable));
    }
}
