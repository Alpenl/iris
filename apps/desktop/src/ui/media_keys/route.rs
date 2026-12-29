//! Convert the application's current media selection into an opaque token.
//! A queued OS event can never target a different player after window close.
use crate::platform::media_keys::{Event, Key, Publication};
use iris_app::transport_target::{Selection, TransportTargets};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Binding {
    selection: Selection,
    playing: bool,
    available: bool,
}

impl Binding {
    fn read(targets: &TransportTargets) -> Option<Self> {
        let id = targets.target()?;
        Some(Self {
            selection: targets.selection(),
            playing: targets.playing_target() == Some(id),
            available: !targets.transitioning(id),
        })
    }
    fn toggles(self, key: Key) -> bool {
        self.available
            && match key {
                Key::Toggle => true,
                Key::Play => !self.playing,
                Key::Pause => self.playing,
            }
    }
}

#[derive(Default)]
pub(super) struct Route {
    generation: u64,
    binding: Option<Binding>,
}

impl Route {
    pub fn update(&mut self, targets: &TransportTargets) -> Option<Publication> {
        let binding = Binding::read(targets);
        if binding == self.binding {
            return None;
        }
        let Some(next) = self.generation.checked_add(1) else {
            self.binding = None;
            return Some(Publication {
                generation: 0,
                playing: None,
            });
        };
        self.binding = binding;
        self.generation = next;
        Some(Publication {
            generation: if binding.is_some_and(|b| b.available) {
                self.generation
            } else {
                0
            },
            playing: binding.map(|b| b.playing),
        })
    }
    pub fn accepts(&self, event: Event, targets: &TransportTargets) -> bool {
        event.generation != 0
            && self.generation == event.generation
            && self.binding == Binding::read(targets)
            && self.binding.is_some_and(|b| b.toggles(event.key))
    }
}

pub(super) fn local_key(name: &str) -> Option<Key> {
    match name {
        "mediaplaypause" | "media-play-pause" => Some(Key::Toggle),
        "mediaplay" | "media-play" => Some(Key::Play),
        "mediapause" | "media-pause" => Some(Key::Pause),
        _ => None,
    }
}

pub(super) fn local_action(targets: &TransportTargets, key: Key, native: bool, held: bool) -> bool {
    !native && !held && Binding::read(targets).is_some_and(|binding| binding.toggles(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::{Action, Phase, Player, Receipt, State};
    fn active(targets: &mut TransportTargets) -> Player {
        let mut c = Player::default();
        let id = c.open("track.wav".into()).unwrap().id();
        assert!(c.observe(id, State::default()));
        targets.selected(id);
        targets.observe(id, Phase::Playing, &[]);
        c
    }
    fn event(key: Key, publication: Publication) -> Event {
        Event {
            key,
            generation: publication.generation,
        }
    }
    #[test]
    fn one_command_path_and_idempotent_play_pause() {
        let mut targets = TransportTargets::default();
        let mut route = Route::default();
        let c = active(&mut targets);
        let now = route.update(&targets).unwrap();
        assert_eq!(now.playing, Some(true));
        assert!(route.update(&targets).is_none());
        assert!(!route.accepts(event(Key::Play, now), &targets));
        assert!(route.accepts(event(Key::Pause, now), &targets));
        let local = local_key("mediaplaypause").unwrap();
        assert_eq!(local, local_key("media-play-pause").unwrap());
        assert_eq!(local_key("space"), None);
        assert!(!local_action(&targets, local, true, false));
        assert!(!local_action(&targets, local, false, true));
        assert!(local_action(&targets, local, false, false));
        let command = c.command(Action::Toggle).unwrap();
        targets.submitted(command);
        assert!(!route.accepts(event(Key::Toggle, now), &targets));
        assert_eq!(route.update(&targets).unwrap().generation, 0);
        targets.observe(command.id(), Phase::Playing, &[Receipt::Applied(command)]);
        assert!(route.update(&targets).is_none());
        assert!(!local_action(&targets, local, false, false));
        targets.observe(command.id(), Phase::Paused, &[]);
        let paused = route.update(&targets).unwrap();
        assert_eq!(paused.playing, Some(false));
        assert_ne!(paused.generation, now.generation);
        assert!(route.accepts(event(Key::Play, paused), &targets));
        assert!(!route.accepts(event(Key::Pause, paused), &targets));
        assert!(!route.accepts(event(Key::Toggle, now), &targets));
    }
    #[test]
    fn a_pause_already_observed_during_dispatch_must_not_toggle_back_to_play() {
        let mut targets = TransportTargets::default();
        let mut route = Route::default();
        active(&mut targets);
        let current = route.update(&targets).unwrap();
        let pause = event(Key::Pause, current);
        assert!(route.accepts(pause, &targets));
        let old = targets.selection();
        targets.observe(targets.target().unwrap(), Phase::Paused, &[]);
        assert_eq!(targets.selection(), old);
        assert!(!route.accepts(pause, &targets));
        let refreshed = route.update(&targets).unwrap();
        assert!(!route.accepts(pause, &targets));
        assert!(route.accepts(event(Key::Play, refreshed), &targets));
    }

    #[test]
    fn fallback_preserves_music_without_retargeting_commands_for_closed_windows() {
        let mut targets = TransportTargets::default();
        let mut route = Route::default();
        active(&mut targets);
        let first = route.update(&targets).unwrap();
        let music = targets.target().unwrap();
        active(&mut targets);
        let second = route.update(&targets).unwrap();
        assert_ne!(targets.target(), Some(music));
        targets.retire(targets.target().unwrap());
        assert!(!route.accepts(event(Key::Toggle, second), &targets));
        let fallback = route.update(&targets).unwrap();
        assert_eq!(targets.target(), Some(music));
        assert!(route.accepts(event(Key::Toggle, fallback), &targets));
        for expired in [first, second] {
            assert!(!route.accepts(event(Key::Toggle, expired), &targets));
        }
        targets.retire(music);
        assert_eq!(
            route.update(&targets),
            Some(Publication {
                generation: 0,
                playing: None
            })
        );
        assert!(!route.accepts(event(Key::Play, fallback), &targets));
        assert!(!local_action(&targets, Key::Toggle, false, false));
    }
}
