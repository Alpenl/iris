//! Read-only view of the playback session for renderers.
//!
//! The UI reads playback through [`PlaybackView`] instead of holding `&Session`.
//! The view only exposes cached state that `Session` already keeps in memory, so
//! no getter here can block on the mpv core or change the playback lifecycle.
//! Synchronous mpv queries (`media_stats`, `audio_devices`, …) stay behind
//! [`super::PlaybackOrchestrator`], which keeps their cached results.

use std::path::Path;

use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::{Chapter, PlaybackState, Session, Track, TrackKind};

use super::SessionPort;

/// Borrowed, non-blocking read access to the current playback session.
pub struct PlaybackView<'a, S = Session> {
    session: &'a S,
    locale: UiLocale,
}

impl PlaybackView<'_> {
    pub fn photo_background(&self) -> iris_core::photo::PhotoBackground {
        self.session.photo_background()
    }

    pub fn photo_version(&self) -> Option<&iris_core::photo::FileVersion> {
        self.session.photo_version()
    }

    pub fn native_photo_rotation(&self) -> Option<u16> {
        self.session.native_photo_rotation()
    }
}

impl<S> Clone for PlaybackView<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for PlaybackView<'_, S> {}

impl<'a, S: SessionPort> PlaybackView<'a, S> {
    pub(crate) const fn new(session: &'a S, locale: UiLocale) -> Self {
        Self { session, locale }
    }

    pub fn state(&self) -> &'a PlaybackState {
        self.session.state()
    }

    pub fn kind(&self) -> Option<Kind> {
        self.session.kind()
    }

    pub fn is_failed(&self) -> bool {
        self.session.is_failed()
    }

    pub fn is_actively_playing(&self) -> bool {
        super::state::is_actively_playing(self.kind(), self.state())
    }

    /// Preparation may have finished while the first frame is still decoding.
    /// A failed photo will never deliver that frame.
    pub fn photo_decode_pending(&self) -> bool {
        self.kind() == Some(Kind::Photo) && !self.state().loaded && !self.is_failed()
    }

    /// A failed source retains its media kind but no longer accepts transforms.
    pub fn can_rotate_or_flip(&self) -> bool {
        matches!(self.kind(), Some(Kind::Photo | Kind::Video)) && !self.is_failed()
    }

    pub fn current(&self) -> Option<&'a Path> {
        self.session.current()
    }

    pub fn current_uri(&self) -> Option<&'a str> {
        self.session.current_uri()
    }

    pub fn current_media_uri(&self) -> Option<MediaUri> {
        self.session.current_media_uri()
    }

    /// Preserve the absence of metadata when retrying a media request.
    pub fn source_title(&self) -> Option<&'a str> {
        self.session.current_title()
    }

    /// Localize missing plugin titles only for presentation. A supplied title
    /// remains genuine metadata even if it matches a translated placeholder.
    pub fn current_title(&self) -> Option<&'a str> {
        self.source_title().or_else(|| {
            self.session
                .has_scoped_stream()
                .then(|| crate::i18n::default_plugin_media_title(self.locale))
        })
    }

    pub fn may_share_current_identity(&self) -> bool {
        self.session.may_share_current_identity()
    }

    pub fn display_size(&self) -> (i64, i64) {
        self.session.display_size()
    }

    pub fn display_rotation(&self) -> u16 {
        self.session.display_rotation()
    }

    pub fn display_flips(&self) -> (bool, bool) {
        self.session.display_flips()
    }

    pub fn tracks_of(&self, kind: TrackKind) -> Vec<&'a Track> {
        self.session.tracks_of(kind)
    }

    /// Chapter that contains `time` (same 50 ms tolerance as `Session::chapter_index_at`).
    pub fn chapter_index_at(&self, time: f64) -> Option<(usize, &'a Chapter)> {
        self.state()
            .chapters
            .iter()
            .enumerate()
            .rfind(|(_, c)| c.time <= time + 0.05)
    }

    pub fn selected_track(&self, kind: TrackKind) -> Option<&'a Track> {
        self.session.selected_track(kind)
    }
}
