//! Cross-controller playback coordination on [`super::AppModel`].
//!
//! Single-controller playback transport commands live directly on
//! [`crate::playback::PlaybackOrchestrator`] via [`AppModel::playback_mut`].

use std::time::Instant;

use super::AppModel;
use crate::playback::{PlaybackActionOutcome, PlaybackEventReport, SessionPort};

impl<S: SessionPort> AppModel<S> {
    pub fn seek_relative_step(&mut self, forward: bool) -> PlaybackActionOutcome {
        self.playback
            .seek_relative_step(self.workbench.settings.seek_step, forward)
    }

    pub fn seek_relative_large(&mut self, forward: bool) -> PlaybackActionOutcome {
        self.playback
            .seek_relative_large(self.workbench.settings.seek_step, forward)
    }

    pub fn recover_after_gpu_reset(
        &mut self,
        reset_gen: u64,
        restored_vid: bool,
        zoom: f64,
        pan: [f64; 2],
    ) -> bool {
        let settings = self.workbench.settings.clone();
        self.playback
            .recover_after_gpu_reset(reset_gen, restored_vid, &settings, zoom, pan)
    }

    pub fn process_session_updates(
        &mut self,
        batch: Vec<S::Update>,
        now: Instant,
    ) -> PlaybackEventReport {
        let media_load_pending = self.has_media_load_pending();
        self.playback.process_session_updates(
            batch,
            media_load_pending,
            self.plugins.scoped_released(),
            self.workbench.settings.on_eof,
            now,
        )
    }
}
