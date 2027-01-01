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
        let request = c.open("track.wav".into()).unwrap();
        let id = request.id();
        assert!(c.observe(id, State::default()));
        targets.selected(&request);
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
    fn document_selection_and_muted_preview_leave_native_pause_and_play_on_music() {
        use iris_app::{LocalBatch, LocalInput, OpenIntent};
        let mut targets = TransportTargets::default();
        let mut route = Route::default();
        let mut music = active(&mut targets);
        let music_id = targets.target().unwrap();
        let mut publication = route.update(&targets).unwrap();
        let reading = LocalBatch::route([LocalInput::File("chapter.pdf".into())]);
        assert_eq!(reading.items()[0].intent(), OpenIntent::Document);
        assert_eq!(reading.start_row(), None);
        let mut reader = Player::default();
        assert!(reader.open_batch(&reading, 0).is_none());
        assert_eq!(reader.phase(), Phase::Empty);
        let mut preview = Player::default();
        let preview_id = preview.open("preview.mp4".into()).unwrap().id();
        targets.advance(None, preview_id);
        assert!(preview.observe(
            preview_id,
            State {
                muted: true,
                ..State::default()
            }
        ));
        targets.observe(preview_id, preview.phase(), &[]);
        assert!(route.update(&targets).is_none());
        for (key, paused) in [(Key::Pause, true), (Key::Play, false)] {
            let request = event(key, publication);
            assert!(route.accepts(request, &targets));
            assert_eq!(targets.target(), Some(music_id));
            let toggle = music.command(Action::Toggle).unwrap();
            targets.submitted(toggle);
            assert_eq!(route.update(&targets).unwrap().generation, 0);
            assert!(music.observe(
                music_id,
                State {
                    paused,
                    ..State::default()
                }
            ));
            targets.observe(music_id, music.phase(), &[Receipt::Applied(toggle)]);
            publication = route.update(&targets).unwrap();
            assert_eq!(publication.playing, Some(!paused));
            assert!(!route.accepts(request, &targets));
            assert_eq!(preview.phase(), Phase::Playing);
            assert!(preview.state().muted);
        }
    }

    #[test]
    fn automatic_return_republishes_for_music_and_rejects_the_fallbacks_queued_pause() {
        let mut targets = TransportTargets::default();
        let mut route = Route::default();
        let _peer = active(&mut targets);
        let peer = targets.target().unwrap();
        let music = active(&mut targets);
        let initial = route.update(&targets).unwrap();
        let pause = music.command(Action::Toggle).unwrap();
        assert!(targets.interrupt(pause));
        assert_eq!(route.update(&targets).unwrap().generation, 0);
        targets.observe(pause.id(), Phase::Paused, &[Receipt::Applied(pause)]);
        assert_eq!(route.update(&targets).unwrap().generation, 0);
        let _sample = active(&mut targets);
        let clip = route.update(&targets).unwrap();
        assert!(route.accepts(event(Key::Pause, clip), &targets));
        targets.retire(targets.target().unwrap());
        let fallback = route.update(&targets).unwrap();
        assert_eq!(targets.target(), Some(peer));
        let delayed = event(Key::Pause, fallback);
        assert!(route.accepts(delayed, &targets));

        assert!(targets.resume(pause));
        let restore = music.command(Action::Toggle).unwrap();
        targets.resuming(restore);
        targets.observe(pause.id(), Phase::Paused, &[Receipt::Applied(restore)]);
        assert!(route.update(&targets).is_none());
        targets.observe(pause.id(), Phase::Playing, &[]);
        assert!(!route.accepts(delayed, &targets));
        let restored = route.update(&targets).unwrap();
        assert_eq!(targets.playing_target(), Some(pause.id()));
        assert!(route.accepts(event(Key::Pause, restored), &targets));
        assert!(!route.accepts(event(Key::Play, restored), &targets));
        for stale in [initial, clip, fallback] {
            assert!(!route.accepts(event(Key::Pause, stale), &targets));
        }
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

    #[test]
    fn m3_2e_background_music_keeps_media_key_ownership_while_pdf_view_is_open() {
        use iris_app::{
            document::{DocumentView, PageTarget},
            resources::{ReadPurpose, ReadSource, ResourceId},
        };
        use std::time::{Duration, Instant};

        // Background music playback owns system media keys.
        let mut targets = TransportTargets::default();
        let mut route = Route::default();
        let music = active(&mut targets);
        let pub_music = route.update(&targets).unwrap();
        assert_eq!(pub_music.playing, Some(true));

        // Opening an independent PDF view and requesting a page does not
        // alter TransportTargets or steal media-key ownership from music.
        let pdf_src = ReadSource::from_bytes(
            ResourceId {
                profile: 1,
                account: 0,
                source: 2,
                object: 3,
                revision: 1,
                representation: 0,
            },
            b"%PDF-1.7\nbody".as_slice().into(),
        );
        let grant = pdf_src
            .grant(
                ReadPurpose::Open,
                0..13,
                Instant::now() + Duration::from_secs(60),
            )
            .unwrap();
        let mut doc = DocumentView::open(grant).unwrap();
        let _req = doc.request(PageTarget::First).unwrap();

        assert!(route.update(&targets).is_none());
        assert!(route.accepts(event(Key::Toggle, pub_music), &targets));
        assert!(route.accepts(event(Key::Pause, pub_music), &targets));
        assert!(music.command(Action::Toggle).is_some());
    }
}
