//! Coalesced `SessionUpdate` event reducer, `load_generation` lifecycle fencing,
//! subtitle flushing, stats refresh throttling, NowPlaying throttling, and GPU reset recovery.

use std::path::PathBuf;
use std::time::Instant;

use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::player::{Command, SeekStatus, SessionEvent, TrackKind};
use iris_core::settings::{OnEof, PhotoDefault, Settings};

use super::ports::{
    CompletedScreenshot, EofOutcome, NowPlayingSnapshot, PlaybackDomainChanges,
    PlaybackEventReport, SessionPort, SubtitleFlushOutcome,
};
use super::speed_boost::SpeedBoostCancelReason;
use super::state::{
    LocalOpenIntent, NOW_PLAYING_MIN_INTERVAL, PendingSubtitle, PlaybackClaimState,
    PlaybackOrchestrator, STATS_REFRESH_INTERVAL, VOLUME_ANNOUNCE_WINDOW, compute_now_playing,
    is_actively_playing, should_prevent_display_sleep, should_recover_after_gpu_reset,
};

struct FolderSkipGuardContext {
    media_load_pending: bool,
    scoped_released: bool,
    scrub_seeking: bool,
    was_paused: bool,
    was_ended: bool,
    saw_ended_now: bool,
    timeline_interrupted: bool,
    has_error: bool,
    loop_file_mode: bool,
}

impl<S: SessionPort> PlaybackOrchestrator<S> {
    /// Applies a batch of session updates and returns pure domain changes, target
    /// sleep-preventer / NowPlaying updates, EOF outcome, and deferred OSD messages.
    pub fn process_session_updates(
        &mut self,
        batch: Vec<S::Update>,
        media_load_pending: bool,
        scoped_released: bool,
        scrub_seeking: bool,
        on_eof: OnEof,
        now: Instant,
    ) -> PlaybackEventReport {
        let batch = S::coalesce_updates(batch);
        let was_actively_playing = is_actively_playing(
            self.session.kind(),
            self.session.is_loaded(),
            self.session.state(),
        );
        let was_ended = self.session.state().ended;
        let was_paused = self.session.state().paused;
        let stepping_frame = self.session.state().seek_status.advancing_frame();
        let was_live = self.session.state().is_live;
        let previous_duration = self.session.state().duration;
        let mut refresh_tracks = false;
        let pause_receipt = self.session.state().pause_receipt;
        let mut pause_failed = false;
        let mut changes = PlaybackDomainChanges::default();
        let mut saw_position: Option<f64> = None;
        let mut position_settled = false;
        let mut advanced_while_playing = false;
        let mut timeline_interrupted = false;
        let mut clock_changed = false;
        let mut saw_ended_now = false;
        let mut saw_paused_true = false;
        let mut saw_unpaused_now = false;
        let mut saw_cache_end = false;
        let mut last_error: Option<i32> = None;

        for update in &batch {
            let seek_before = self.session.state().seek_status;
            let position_before = self.session.state().time_pos;
            let loaded_before = self.session.is_loaded();
            let failed_before = self.session.is_failed();
            let Some(mut ev) = self.session.apply_update(update) else {
                continue;
            };
            refresh_tracks |= matches!(
                ev,
                SessionEvent::QueueOverflow | SessionEvent::TracksChanged
            );
            if matches!(ev, SessionEvent::Seek | SessionEvent::QueueOverflow) {
                // A seek or lost events break continuity with earlier position samples.
                timeline_interrupted = true;
                saw_position = None;
                advanced_while_playing = false;
            }
            if matches!(ev, SessionEvent::QueueOverflow) {
                // A resync invalidates pending pause acknowledgements and can
                // also recover a lost FILE_LOADED or END_FILE for this entry.
                pause_failed = true;
                changes.other_session_changed = true;
                // The same snapshot can already be at EOF, even when it also
                // recovers FILE_LOADED. There may be no later property event.
                saw_ended_now |= self.session.state().ended;
                if !loaded_before && self.session.is_loaded() {
                    ev = &SessionEvent::Loaded;
                } else if !failed_before && self.session.is_failed() {
                    ev = &SessionEvent::Error(-1);
                }
            }
            clock_changed |= matches!(
                ev,
                SessionEvent::Position(_)
                    | SessionEvent::Duration(_)
                    | SessionEvent::Seekable(_)
                    | SessionEvent::Paused(_)
                    | SessionEvent::Speed(_)
                    | SessionEvent::Buffering(_)
                    | SessionEvent::Ended(_)
                    | SessionEvent::QueueOverflow
                    | SessionEvent::Error(_)
                    | SessionEvent::Loaded
            );
            match ev {
                SessionEvent::Seek => {
                    self.seek_progress_ready = false;
                    changes.seek_settled = false;
                    changes.seeked = true;
                    clock_changed = true;
                }
                SessionEvent::Position(_) => {
                    // Use the same presentation position as timed text and the player UI.
                    let t = self.session.state().time_pos;
                    saw_position = Some(t);
                    // A tick queued before scrub release can precede the seek reply.
                    // Check here, before a later overflow can clear the receipt.
                    position_settled = self.session.state().seek_status == SeekStatus::Settled;
                    // A resume, tick and pause can arrive together. A transient
                    // unpause during a forward frame step is not continuous play.
                    advanced_while_playing |= position_settled
                        && t.is_finite()
                        && t != position_before
                        && (was_actively_playing
                            || (!stepping_frame && self.is_actively_playing()));
                    if seek_before == SeekStatus::AwaitingPosition {
                        self.seek_progress_ready = true;
                        changes.seek_settled = true;
                    }
                }
                SessionEvent::StepObserved { .. }
                    if matches!(seek_before, SeekStatus::LandingStep(_))
                        && self.session.state().seek_status == SeekStatus::Settled =>
                {
                    self.seek_progress_ready = true;
                    changes.seek_settled = true;
                }
                SessionEvent::CommandReply { id, error } if Some(*id) == pause_receipt => {
                    pause_failed = *error < 0;
                }
                SessionEvent::Duration(_) => changes.duration_changed = true,
                SessionEvent::Paused(true) => saw_paused_true = true,
                SessionEvent::Paused(false) => saw_unpaused_now = true,
                SessionEvent::Speed(_) => {
                    changes.pause_or_speed_changed = true;
                }
                SessionEvent::Ended(true) => saw_ended_now = true,
                SessionEvent::Audio(_) => changes.audio_track_changed = true,
                SessionEvent::SubtitleTrack(_) | SessionEvent::TracksChanged => {
                    changes.subtitle_track_changed = true;
                }
                SessionEvent::SubTextChanged(_) | SessionEvent::SecondarySubTextChanged(_) => {
                    changes.sub_text_changed = true;
                }
                SessionEvent::Volume(v) => {
                    if v.is_finite() && *v > 0.5 {
                        self.last_nonzero_volume = *v;
                    }
                    changes.volume_changed = true;
                }
                SessionEvent::Buffering(_) => changes.buffering_changed = true,
                SessionEvent::Loaded => {
                    changes.loaded = true;
                    self.seek_progress_ready = false;
                    changes.seek_settled = false;
                    changes.loaded_or_reconfigured = true;
                }
                SessionEvent::Reconfigured => {
                    changes.loaded_or_reconfigured = true;
                }
                SessionEvent::CacheEnd(_) => saw_cache_end = true,
                SessionEvent::AudioDevices(list) => {
                    self.audio_devices.clone_from(list);
                    changes.audio_devices_changed = true;
                }
                SessionEvent::Error(code) => last_error = Some(*code),
                _ => changes.other_session_changed = true,
            }
        }
        // A track-list refresh can recover a lost aid event. Compare the actual
        // selection so an unrelated refresh doesn't announce a track switch.
        let selected_audio = |session: &S| {
            session
                .selected_track(TrackKind::Audio)
                .map(|track| (track.id, track.external))
        };
        let before_refresh = refresh_tracks.then(|| selected_audio(&self.session));
        self.session.flush_deferred();
        if let Some(previous) = before_refresh {
            changes.audio_track_changed |= previous != selected_audio(&self.session);
        }
        let completed_screenshots: Vec<CompletedScreenshot> = self
            .session
            .take_completed_screenshots()
            .into_iter()
            .map(|item| {
                let copy_to_clipboard = self
                    .pending_screenshot_clipboard
                    .remove(&item.id)
                    .unwrap_or(false);
                CompletedScreenshot {
                    id: item.id,
                    path: item.path,
                    copy_to_clipboard,
                    error: item.error,
                }
            })
            .collect();
        if changes.loaded_or_reconfigured {
            self.bump_all_subtitle_track_revisions(true);
        } else if changes.subtitle_track_changed {
            self.bump_all_subtitle_track_revisions(false);
        }
        if self.session.state().is_live != was_live
            || self.session.state().duration != previous_duration
        {
            clock_changed = true;
            changes.duration_changed = true;
        }

        let kind = self.session.kind();
        changes.media_kind = kind;
        if changes.loaded_or_reconfigured
            && !media_load_pending
            && self.playback_claim.yielded_load_generation() == Some(self.load.generation)
            && self.is_timed_media()
            && !self.session.state().paused
            && !self.playback_claim.is_awaiting_pause_ack()
            && self.session.execute(Command::SetPaused(true)).is_ok()
        {
            self.playback_claim = PlaybackClaimState::Yielded {
                load_generation: Some(self.load.generation),
                awaiting_pause_ack: !self.session.state().paused,
            };
        }
        if self.load.loading_visible
            && !media_load_pending
            && (last_error.is_some() || !self.view().photo_decode_pending())
        {
            self.load.loading_visible = false;
        }

        let is_loaded = self.session.is_loaded();
        let should_flush_subtitles =
            changes.loaded_or_reconfigured && is_loaded && !media_load_pending;
        let sleep_prevent_active =
            should_prevent_display_sleep(kind, is_loaded, self.session.state());

        // Media replacement resets the guard at open commit. A later backend
        // load confirmation or video reconfiguration belongs to that same entry.
        if scrub_seeking {
            self.eof_advance_guard.arm_scrub_seek();
        }

        let (duration, paused, ended, loop_file, cache_end) = {
            let state = self.session.state();
            let buffer = (!state.is_live)
                .then_some(state.cache_end)
                .flatten()
                .filter(|v| v.is_finite() && *v > 0.);
            (
                state.duration,
                state.paused,
                state.ended,
                state.loop_file,
                buffer,
            )
        };

        // Overflow can recover a pause transition without either the property
        // event or its command reply. Keep explicit observations for same-value acks.
        let became_paused = paused && (!was_paused || advanced_while_playing);
        saw_paused_true |= became_paused;
        saw_unpaused_now |= was_paused && !paused;
        changes.pause_or_speed_changed |= saw_paused_true || saw_unpaused_now;
        if ((saw_ended_now && ended) || (saw_paused_true && paused))
            && self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease)
        {
            changes.pause_or_speed_changed = true;
            clock_changed = true;
        }

        let force_now_playing = changes.pause_or_speed_changed
            || changes.loaded_or_reconfigured
            || was_ended != ended
            || (paused && (saw_position.is_some() || changes.duration_changed));
        let mut now_playing_updated =
            if force_now_playing || saw_position.is_some() || changes.duration_changed {
                self.poll_now_playing(force_now_playing, now)
            } else {
                None
            };

        let suppress_folder_skip = self.should_suppress_folder_skip(FolderSkipGuardContext {
            media_load_pending,
            scoped_released,
            scrub_seeking,
            was_paused,
            was_ended,
            saw_ended_now,
            timeline_interrupted,
            has_error: last_error.is_some(),
            loop_file_mode: on_eof.is_loop_file(),
        });
        // An older Seek can arrive while the latest command is still pending.
        // Only the transport's settled samples can cross an outro or release a scrub.
        let settled_position = saw_position.filter(|_| position_settled);
        self.apply_folder_skip(settled_position, suppress_folder_skip, now);

        // A reply or overflow resync retires the pause receipt. An explicit
        // Play during a frame step can leave pause=no unchanged throughout.
        let pause_resolved =
            pause_receipt.is_some() && self.session.state().pause_receipt.is_none();
        if !stepping_frame && (saw_unpaused_now || (pause_resolved && !paused)) {
            self.eof_advance_guard.on_unpaused();
        }
        self.eof_advance_guard.on_playback_progress(
            scrub_seeking,
            paused,
            ended,
            saw_ended_now,
            duration,
            settled_position,
        );

        let mut eof_outcome = EofOutcome::None;
        if saw_ended_now && !was_ended && !media_load_pending && !scoped_released && ended {
            let valid_av = matches!(kind, Some(Kind::Video | Kind::Audio))
                && !self.session.state().is_live
                && duration.is_finite()
                && duration > 0.0;
            let user_seek_at_eof = self.eof_advance_guard.suppresses_eof_auto_advance(
                scrub_seeking,
                was_paused,
                paused,
                changes.seeked,
            );
            self.eof_advance_guard.on_eof_absorbed(scrub_seeking);
            if valid_av && !loop_file && !user_seek_at_eof && on_eof.auto_advances() {
                eof_outcome = EofOutcome::SaveAndStepNext {
                    wrap: on_eof.wraps_on_eof(),
                    shuffle: on_eof == OnEof::Shuffle,
                };
            } else {
                changes.ended_settled = true;
                eof_outcome = EofOutcome::SaveAndSettle;
            }
        }

        let mut osd_messages = Vec::new();
        let locale = self.locale;
        if changes.audio_track_changed && self.deferred_osd.audio {
            self.deferred_osd.audio = false;
            let label = self.session.selected_track(TrackKind::Audio).map_or_else(
                || locale.pick("无音轨", "No Audio").into(),
                |tr| crate::i18n::track_label(locale, tr),
            );
            let prefix = locale.pick("音轨", "Audio");
            osd_messages.push(format!("{prefix} · {label}"));
        }
        let mut cycled_subtitle_track = None;
        if changes.subtitle_track_changed && self.deferred_osd.sub {
            self.deferred_osd.sub = false;
            let selected = self.session.selected_track(TrackKind::Sub);
            if let Some(tr) = selected {
                cycled_subtitle_track = Some((tr.lang.clone(), tr.title.clone()));
            }
            let label = selected.map_or_else(
                || locale.pick("无字幕", "No Subtitle").into(),
                |tr| crate::i18n::track_label(locale, tr),
            );
            let prefix = locale.pick("字幕", "Subtitle");
            osd_messages.push(format!("{prefix} · {label}"));
        }
        if changes.volume_changed
            && self
                .deferred_osd
                .volume
                .take()
                .is_some_and(|req| now.saturating_duration_since(req) < VOLUME_ANNOUNCE_WINDOW)
        {
            let volume = self.session.state().volume;
            let prefix = locale.pick("音量", "Volume");
            osd_messages.push(format!("{prefix} · {volume:.0}%"));
        }

        let mut error_code = None;
        if let Some(code) = last_error
            && !media_load_pending
            && !scoped_released
        {
            self.pending_subtitles.clear();
            self.clear_playback_claim();
            self.reset_transient_media_state();
            now_playing_updated = self.poll_now_playing(true, now);
            changes.error_surfaced = true;
            error_code = Some(code);
        }

        let now_actively_playing =
            is_actively_playing(kind, self.session.is_loaded(), self.session.state());
        let became_actively_playing = !was_actively_playing
            && now_actively_playing
            && !media_load_pending
            && !self.is_yielded();
        // The same pause value may belong to an older command. Wait for the
        // latest command reply and the matching property in either order. A
        // coalesced property may already have the desired value at reply time.
        if self.session.state().pause_receipt.is_none() {
            if (pause_failed
                || ((saw_unpaused_now || pause_resolved) && !paused)
                || (saw_ended_now && ended))
                && self.playback_claim.is_unpause_pending()
            {
                self.playback_claim = PlaybackClaimState::Active;
            }
            if pause_failed || ((saw_paused_true || pause_resolved) && paused) {
                self.playback_claim.acknowledge_pause();
            }
        }
        let flush_ready_seek = !scrub_seeking
            && self.seek_progress_ready
            && self.session.state().seek_status == SeekStatus::Settled;
        if flush_ready_seek {
            self.seek_progress_ready = false;
        }
        let should_flush_progress = !media_load_pending
            && !scoped_released
            && !scrub_seeking
            && !ended
            && eof_outcome == EofOutcome::None
            && (became_paused || flush_ready_seek);

        PlaybackEventReport {
            changes,
            position: saw_position,
            advanced_while_playing,
            cache_duration_changed: saw_cache_end,
            duration,
            paused,
            ended,
            cache_end,
            clock_changed,
            became_actively_playing,
            should_flush_progress,
            should_flush_subtitles,
            sleep_prevent_active,
            now_playing_updated,
            eof_outcome,
            osd_messages,
            completed_screenshots,
            error_code,
            cycled_subtitle_track,
            workbench_synced: false,
        }
    }

    /// Suppresses automatic intro/outro folder-skip jumps while media is transitioning,
    /// during user scrub/seek/frame-step interaction, or when paused, ended, errored, or looping.
    const fn should_suppress_folder_skip(&self, guard: FolderSkipGuardContext) -> bool {
        let transitioning = guard.media_load_pending || guard.scoped_released;
        let user_interacting =
            guard.scrub_seeking || self.eof_advance_guard.is_active() || guard.timeline_interrupted;
        let non_advancing_state = guard.was_paused
            || guard.was_ended
            || guard.saw_ended_now
            || guard.has_error
            || guard.loop_file_mode;
        transitioning || user_interacting || non_advancing_state
    }

    fn reset_transient_media_state(&mut self) {
        self.forget_folder_skip();
        self.deferred_osd.clear();
        self.speed_ramp = None;
        self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        self.eof_advance_guard.reset();
        self.seek_progress_ready = false;
    }

    /// Starts a local path or multi-file queue preparation, advancing `load_generation`.
    pub fn begin_local_load(&mut self, pending_path: Option<PathBuf>) -> u64 {
        self.begin_uri_load(pending_path.map(MediaUri::Local), LocalOpenIntent::Select)
    }

    /// Starts a local or archive media preparation, advancing `load_generation`.
    pub fn begin_uri_load(
        &mut self,
        pending_uri: Option<MediaUri>,
        intent: LocalOpenIntent,
    ) -> u64 {
        self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        self.load.generation += 1;
        self.load.pending_local = pending_uri.map(|uri| (uri, intent));
        self.load.loading_visible = false;
        self.clear_yielded_load_generation();
        self.load.generation
    }

    /// Starts a direct remote HTTP/HTTPS load, immediately marking `loading_visible` true.
    pub fn begin_remote_load(&mut self) -> u64 {
        self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        self.load.generation += 1;
        self.load.failed_photo = None;
        self.load.pending_local = None;
        self.load.loading_visible = true;
        self.clear_yielded_load_generation();
        self.load.generation
    }

    /// Starts an asynchronous plugin stream resolve, clearing local preparation and deferred subtitles.
    pub fn begin_plugin_resolve(&mut self) -> u64 {
        self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        self.load.generation += 1;
        self.load.failed_photo = None;
        self.load.pending_local = None;
        self.load.loading_visible = true;
        self.pending_subtitles.clear();
        self.clear_yielded_load_generation();
        self.load.generation
    }

    /// Cancels any pending local/archive/remote/plugin media load state and invalidates its `load_generation`.
    pub fn cancel_in_flight_load(&mut self, had_external_load: bool) -> bool {
        let was_local = self.load.pending_local.take().is_some();
        if was_local || had_external_load {
            self.load.generation += 1;
            self.load.loading_visible = false;
            self.pending_subtitles.clear();
            self.clear_yielded_load_generation();
            return true;
        }
        false
    }

    /// Preparation and first photo decode have distinct generations. A timer
    /// from either phase must never reveal the pill for a different load.
    pub fn maybe_show_loading_indicator(&mut self, generation: u64) -> bool {
        if self.load.generation == generation
            && (self.load.pending_local.is_some()
                || (self.session.current_media_uri().is_some()
                    && self.view().photo_decode_pending()))
        {
            self.load.loading_visible = true;
            return true;
        }
        false
    }

    /// Consume the intent belonging to this exact local or archive preparation.
    pub(crate) fn accept_prepared_local_load(
        &mut self,
        generation: u64,
    ) -> Option<LocalOpenIntent> {
        let intent = self.load.pending_local.as_ref()?.1;
        self.accept_prepared_load(generation).then_some(intent)
    }

    /// Validates an async media preparation result against `generation`, advancing `PendingSubtitles`
    /// onto the committed open generation and clearing local preparation and `loading_visible`.
    pub fn accept_prepared_load(&mut self, generation: u64) -> bool {
        if self.load.generation != generation {
            return false;
        }
        self.commit_media_open_generation();
        true
    }

    /// Commits a synchronous media open (e.g. admitted plugin `ScopedPlayback`), advancing
    /// `load_generation` and carrying forward any matching `PendingSubtitles` and yield mark.
    pub fn commit_media_open_generation(&mut self) -> u64 {
        self.load.failed_photo = None;
        self.load.pending_local = None;
        let prev = self.load.generation;
        self.load.generation += 1;
        self.pending_subtitles.advance(prev, self.load.generation);
        if let PlaybackClaimState::Yielded {
            load_generation,
            awaiting_pause_ack,
        } = self.playback_claim
        {
            let next_gen = (load_generation == Some(prev)).then_some(self.load.generation);
            self.playback_claim = if next_gen.is_some() || awaiting_pause_ack {
                PlaybackClaimState::Yielded {
                    load_generation: next_gen,
                    awaiting_pause_ack,
                }
            } else {
                PlaybackClaimState::Active
            };
        }
        self.load.loading_visible = false;
        self.load.generation
    }

    /// Resets per-media cached stats, transient OSD/ramp state, per-media ownership
    /// takeover, bumps subtitle track revisions, and arms `pending_photo_actual`
    /// when a new media open succeeds.
    /// A yielded timed load stays paused so it cannot reclaim playback from a sibling.
    pub fn on_media_open_succeeded(&mut self, photo_default: PhotoDefault) {
        // Accepting a preparation result can still fail before it replaces the session.
        self.load.committed_generation = self.load.generation;
        self.reset_transient_media_state();
        self.reset_media_ownership();
        self.bump_all_subtitle_track_revisions(true);
        self.load.failed_photo = None;
        self.load.pending_photo_actual =
            self.session.kind() == Some(Kind::Photo) && photo_default == PhotoDefault::Actual;
        self.cached_stats = None;
        if self.playback_claim.yielded_load_generation() == Some(self.load.generation)
            && self.is_timed_media()
        {
            if !self.session.state().paused {
                let _ = self.session.execute(Command::SetPaused(true));
            }
            self.playback_claim = PlaybackClaimState::Yielded {
                load_generation: Some(self.load.generation),
                awaiting_pause_ack: !self.session.state().paused,
            };
        } else {
            self.clear_playback_claim();
        }
    }

    /// Clears deferred subtitles, playback claim, transient OSD/ramp state, cached stats,
    /// subtitle track revisions, and forces a NowPlaying refresh after a failed media open.
    pub fn on_media_open_failed(&mut self, now: Instant) -> Option<Option<NowPlayingSnapshot>> {
        self.clear_playback_claim();
        self.reset_transient_media_state();
        self.load.loading_visible = false;
        self.load.pending_photo_actual = false;
        self.pending_subtitles.clear();
        self.cached_stats = None;
        self.subtitle_track_revisions.clear();
        self.poll_now_playing(true, now)
    }

    /// Resets per-media ownership, cached stats, pending loads/subtitles, folder skip state,
    /// and transient OSD/ramp flags after playback stops.
    pub fn on_media_stopped(&mut self) {
        self.clear_playback_claim();
        self.reset_transient_media_state();
        self.reset_media_ownership();
        self.subtitle_track_revisions.clear();
        self.load.failed_photo = None;
        self.load.pending_local = None;
        self.load.generation = self.load.generation.wrapping_add(1);
        self.load.committed_generation = self.load.generation;
        self.load.loading_visible = false;
        self.load.pending_photo_actual = false;
        self.pending_subtitles.clear();
        self.cached_stats = None;
    }

    /// Attaches external subtitle sidecars to the current `load_generation` and reports whether
    /// they can be flushed immediately.
    pub fn enqueue_subtitles(
        &mut self,
        subtitles: Vec<PendingSubtitle>,
        media_load_pending: bool,
    ) -> bool {
        if subtitles.is_empty() {
            return false;
        }
        self.pending_subtitles.add(self.load.generation, subtitles);
        !media_load_pending && (self.session.is_loaded() || self.session.kind().is_none())
    }

    /// Flushes any `PendingSubtitles` matching the current `load_generation` into `Session`.
    pub fn flush_pending_subtitles(&mut self) -> SubtitleFlushOutcome {
        self.flush_pending_subtitles_detailed().0
    }

    /// Flushes `PendingSubtitles` and also reports whether at least one `Primary`
    /// subtitle track was attached successfully.
    pub(crate) fn flush_pending_subtitles_detailed(&mut self) -> (SubtitleFlushOutcome, bool) {
        let entries = self.pending_subtitles.take(self.load.generation);
        if entries.is_empty() {
            return (SubtitleFlushOutcome::Empty, false);
        }
        if !matches!(self.session.kind(), Some(Kind::Video | Kind::Audio)) {
            return (SubtitleFlushOutcome::MediaNotReady, false);
        }
        let count = entries.len();
        let mut failed = 0;
        let mut loaded_primary = false;
        let mut last_error = None;
        for entry in entries {
            let is_primary = entry.slot == iris_core::player::SubtitleSlot::Primary;
            let result = std::path::absolute(&entry.path)
                .map_err(anyhow::Error::from)
                .and_then(|local| {
                    self.session.execute(Command::LoadSubtitle {
                        path: local,
                        slot: entry.slot,
                    })
                });
            match result {
                Ok(_) => {
                    if is_primary {
                        loaded_primary = true;
                    }
                }
                Err(error) => {
                    failed += 1;
                    last_error = Some(error);
                }
            }
        }
        if count > failed {
            self.bump_all_subtitle_track_revisions(false);
        }
        let out = if let Some(last_error) = last_error {
            SubtitleFlushOutcome::PartialFailure {
                count,
                failed,
                last_error,
            }
        } else {
            SubtitleFlushOutcome::Loaded { count }
        };
        (out, loaded_primary)
    }

    /// Refreshes full or dynamic `MediaStats` and updates `last_stats_refresh`.
    pub fn refresh_cached_stats(&mut self, full: bool, now: Instant) {
        // An open Info panel must not force a synchronous mpv query while a
        // large local image is decoding. Loaded triggers a full refresh.
        if self.view().photo_decode_pending() && self.session.current_media_uri().is_some() {
            self.cached_stats = None;
        } else if full || self.cached_stats.is_none() {
            self.cached_stats = Some(self.session.media_stats());
        } else if let Some(stats) = &mut self.cached_stats {
            self.session.refresh_dynamic_stats(stats);
        }
        self.last_stats_refresh = now;
    }

    /// Refreshes dynamic `MediaStats` at most once per [`STATS_REFRESH_INTERVAL`] (`1s`).
    pub fn refresh_stats_if_due(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.last_stats_refresh) >= STATS_REFRESH_INTERVAL {
            self.refresh_cached_stats(false, now);
            return true;
        }
        false
    }

    /// Throttles NowPlaying updates to `2s` unless `force` is set.
    pub fn poll_now_playing(
        &mut self,
        force: bool,
        now: Instant,
    ) -> Option<Option<NowPlayingSnapshot>> {
        if !force && now.saturating_duration_since(self.last_now_playing) < NOW_PLAYING_MIN_INTERVAL
        {
            return None;
        }
        self.last_now_playing = now;
        Some(compute_now_playing(self.view()))
    }

    /// Evaluates [`should_recover_after_gpu_reset`] and triggers `Session::recover_unloaded_after_gpu_reset`
    /// when the reset generation still matches and the active video track was not already restored.
    pub fn recover_after_gpu_reset(
        &mut self,
        reset_gen: u64,
        restored_vid: bool,
        settings: &Settings,
        zoom: f64,
        pan: [f64; 2],
    ) -> bool {
        if !should_recover_after_gpu_reset(
            reset_gen,
            self.load.generation,
            self.session.kind(),
            self.session.is_loaded(),
            restored_vid,
        ) {
            return false;
        }
        self.session
            .recover_unloaded_after_gpu_reset(settings, zoom, pan);
        if self.is_yielded() && self.is_timed_media() && !self.session.state().paused {
            let _ = self.session.execute(Command::SetPaused(true));
        }
        true
    }
}
