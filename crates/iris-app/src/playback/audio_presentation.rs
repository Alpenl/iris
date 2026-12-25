//! Generation-bound display facts for the currently playing local audio source.

use std::path::PathBuf;

use iris_core::audio_source::{AudioLyricsState, AudioSourceFacts};
use iris_core::lyrics::AudioLyrics;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AudioPresentationKey {
    pub path: PathBuf,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioPresentationRequest {
    pub ticket: u64,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedLyricsRequest {
    pub ticket: u64,
    pub path: PathBuf,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Loading {
        key: AudioPresentationKey,
        ticket: u64,
    },
    Ready {
        key: AudioPresentationKey,
        ticket: u64,
        facts: Box<AudioSourceFacts>,
    },
    Failed {
        key: AudioPresentationKey,
    },
}

#[derive(Default)]
pub(crate) struct AudioPresentationState {
    next_ticket: u64,
    next_lyrics_ticket: u64,
    selected_lyrics: Option<(u64, AudioPresentationKey)>,
    phase: Phase,
}

impl AudioPresentationState {
    pub(crate) fn request(
        &mut self,
        key: Option<AudioPresentationKey>,
    ) -> Option<AudioPresentationRequest> {
        let Some(key) = key else {
            self.phase = Phase::Idle;
            self.selected_lyrics = None;
            return None;
        };
        match &self.phase {
            Phase::Loading { key: active, .. }
            | Phase::Ready { key: active, .. }
            | Phase::Failed { key: active }
                if active == &key =>
            {
                return None;
            }
            _ => {}
        }
        self.next_ticket = self.next_ticket.wrapping_add(1).max(1);
        self.selected_lyrics = None;
        let ticket = self.next_ticket;
        self.phase = Phase::Loading {
            key: key.clone(),
            ticket,
        };
        Some(AudioPresentationRequest {
            ticket,
            path: key.path,
        })
    }

    pub(crate) fn retry(
        &mut self,
        key: Option<AudioPresentationKey>,
    ) -> Option<AudioPresentationRequest> {
        match (&key, &self.phase) {
            (
                Some(next),
                Phase::Loading { key, .. } | Phase::Ready { key, .. } | Phase::Failed { key },
            ) if key == next => {}
            _ => return self.request(key),
        }
        self.phase = Phase::Idle;
        self.request(key)
    }

    pub(crate) fn complete(
        &mut self,
        ticket: u64,
        result: Result<AudioSourceFacts, String>,
    ) -> bool {
        let Phase::Loading {
            key,
            ticket: active,
        } = &self.phase
        else {
            return false;
        };
        if *active != ticket {
            return false;
        }
        let key = key.clone();
        self.phase = match result {
            Ok(facts) => Phase::Ready {
                key,
                ticket,
                facts: Box::new(facts),
            },
            Err(_) => Phase::Failed { key },
        };
        true
    }

    pub(crate) fn invalidate(&mut self) {
        self.phase = Phase::Idle;
        self.selected_lyrics = None;
    }

    pub(crate) fn begin_selected_lyrics(
        &mut self,
        key: Option<AudioPresentationKey>,
        path: PathBuf,
    ) -> Option<SelectedLyricsRequest> {
        let key = key?;
        let Phase::Ready {
            key: active, facts, ..
        } = &mut self.phase
        else {
            return None;
        };
        if active != &key {
            return None;
        }
        self.next_lyrics_ticket = self.next_lyrics_ticket.wrapping_add(1).max(1);
        let ticket = self.next_lyrics_ticket;
        facts.lyrics = AudioLyricsState::Loading;
        self.selected_lyrics = Some((ticket, key));
        Some(SelectedLyricsRequest { ticket, path })
    }

    pub(crate) fn complete_selected_lyrics(
        &mut self,
        ticket: u64,
        result: Result<AudioLyrics, String>,
    ) -> bool {
        let Some((active_ticket, key)) = &self.selected_lyrics else {
            return false;
        };
        if *active_ticket != ticket {
            return false;
        }
        let Phase::Ready {
            key: active, facts, ..
        } = &mut self.phase
        else {
            return false;
        };
        if active != key {
            return false;
        }
        facts.lyrics = match result {
            Ok(lyrics) => AudioLyricsState::Ready(lyrics),
            Err(_) => AudioLyricsState::Failed,
        };
        self.selected_lyrics = None;
        true
    }

    pub(crate) fn facts_for(&self, key: &AudioPresentationKey) -> Option<&AudioSourceFacts> {
        match &self.phase {
            Phase::Ready {
                key: active, facts, ..
            } if active == key => Some(facts.as_ref()),
            _ => None,
        }
    }

    pub(crate) fn revision_for(&self, key: &AudioPresentationKey) -> Option<u64> {
        match &self.phase {
            Phase::Ready {
                key: active,
                ticket,
                ..
            } if active == key => Some(*ticket),
            _ => None,
        }
    }

    pub(crate) fn is_loading_for(&self, key: &AudioPresentationKey) -> bool {
        matches!(&self.phase, Phase::Loading { key: active, .. } if active == key)
    }

    pub(crate) fn has_failed_for(&self, key: &AudioPresentationKey) -> bool {
        matches!(&self.phase, Phase::Failed { key: active } if active == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::audio_source::AudioSourceSpec;

    fn key(path: &str, generation: u64) -> AudioPresentationKey {
        AudioPresentationKey {
            path: PathBuf::from(path),
            generation,
        }
    }

    fn facts(title: &str) -> AudioSourceFacts {
        AudioSourceFacts {
            presentation: iris_core::audio_source::AudioPresentation {
                title: Some(title.into()),
                ..Default::default()
            },
            source: AudioSourceSpec::default(),
            cover: None,
            lyrics: iris_core::audio_source::AudioLyricsState::Missing,
        }
    }

    #[test]
    fn one_request_per_identity_until_identity_changes_or_retry() {
        let mut state = AudioPresentationState::default();
        let first = state.request(Some(key("a.flac", 1))).unwrap();
        assert_eq!(first.ticket, 1);
        assert!(state.request(Some(key("a.flac", 1))).is_none());
        assert!(state.complete(first.ticket, Ok(facts("A"))));
        assert!(state.request(Some(key("a.flac", 1))).is_none());
        assert!(state.retry(Some(key("a.flac", 1))).is_some());

        let second = state.request(Some(key("b.flac", 1))).unwrap();
        assert!(second.ticket > first.ticket);
        assert!(state.facts_for(&key("b.flac", 1)).is_none());
    }

    #[test]
    fn late_results_and_errors_cannot_replace_the_current_track() {
        let mut state = AudioPresentationState::default();
        let first = state.request(Some(key("a.flac", 1))).unwrap();
        let second = state.request(Some(key("b.flac", 1))).unwrap();

        assert!(!state.complete(first.ticket, Ok(facts("A"))));
        assert!(!state.complete(first.ticket, Err("late".into())));
        assert!(state.facts_for(&key("b.flac", 1)).is_none());
        assert!(state.complete(second.ticket, Ok(facts("B"))));
        assert_eq!(
            state
                .facts_for(&key("b.flac", 1))
                .and_then(|facts| facts.presentation.title.as_deref()),
            Some("B")
        );
    }

    #[test]
    fn invalidating_during_io_does_not_publish_old_facts_to_a_new_request() {
        let mut state = AudioPresentationState::default();
        let old = state.request(Some(key("a.flac", 1))).unwrap();
        state.invalidate();
        let new = state.request(Some(key("b.flac", 1))).unwrap();
        assert!(!state.complete(old.ticket, Ok(facts("A"))));
        assert!(state.complete(new.ticket, Ok(facts("B"))));
        assert_eq!(
            state
                .facts_for(&key("b.flac", 1))
                .and_then(|facts| facts.presentation.title.as_deref()),
            Some("B")
        );
    }

    #[test]
    fn failure_is_explicit_and_is_not_retried_on_each_render() {
        let mut state = AudioPresentationState::default();
        let request = state.request(Some(key("broken.mp3", 1))).unwrap();
        assert!(state.complete(request.ticket, Err("bad".into())));
        assert!(state.has_failed_for(&key("broken.mp3", 1)));
        assert!(state.request(Some(key("broken.mp3", 1))).is_none());
    }
}
