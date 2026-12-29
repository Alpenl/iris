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
    MediaOpenIntent, NOW_PLAYING_MIN_INTERVAL, PendingSubtitle, PlaybackClaimState,
    PlaybackOrchestrator, STATS_REFRESH_INTERVAL, VOLUME_ANNOUNCE_WINDOW, compute_now_playing,
    is_actively_playing, should_prevent_display_sleep, should_recover_after_gpu_reset,
};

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
        let was_yielded = self.is_yielded();
        let was_paused = self.session.state().paused;
        let stepping_frame = self.session.state().seek_status.advancing_frame();
        let was_live = self.session.state().is_live;
        let previous_duration = self.session.state().duration;
        let mut refresh_tracks = false;
        let pause_receipt = self.session.state().pause_receipt;
        let mut pause_failed = false;
        let mut resynced = false;
        let mut changes = PlaybackDomainChanges::default();
        let mut saw_position: Option<f64> = None;
        let mut position_settled = false;
        let mut advanced_while_playing = false;
        let mut timeline_interrupted = false;
        let mut clock_changed = false;
        let mut playing_at_eof = None;
        let mut saw_paused_true = false;
        let mut saw_unpaused_now = false;
        let mut saw_cache_end = false;
        let mut last_error: Option<i32> = None;

        for update in &batch {
            let paused_before = self.session.state().paused;
            let pause_pending = self.session.state().pause_receipt.is_some();
            let seek_before = self.session.state().seek_status;
            let position_before = self.session.state().time_pos;
            let loaded_before = self.session.is_loaded();
            let failed_before = self.session.is_failed();
            let Some(mut ev) = self.session.apply_update(update) else {
                continue;
            };
            // keep-open can deliver Paused(true) before Ended(true), even
            // across drains. Only an unrequested transition preserves play.
            let paused = self.session.state().paused;
            if paused != paused_before {
                self.eof_advance_guard.backend_pause = paused
                    && self.session.is_loaded()
                    && !was_ended
                    && !was_yielded
                    && !pause_pending
                    && !seek_before.is_step();
            }
            // A native seek has no submission. Do not confuse it with a
            // seek already dispatched during playback (e.g. an outro skip).
            if matches!(ev, SessionEvent::Seek) && seek_before == SeekStatus::Settled {
                self.eof_advance_guard.backend_pause = false;
            }
            // A switch can be reported before the decoder format, even when
            // paused. Keep the open Info panel in sync with accepted samples.
            if let Some(stats) = &mut self.cached_stats {
                match ev {
                    SessionEvent::AudioBitrate(rate) => {
                        stats.audio_bitrate = rate.map(|v| v as f64)
                    }
                    SessionEvent::AudioParameters { .. } | SessionEvent::QueueOverflow => {
                        let audio = &self.session.state().audio_parameters;
                        let codec = audio.codec.as_deref().unwrap_or_default();
                        let channels = audio.channels.as_deref().unwrap_or_default();
                        codec.clone_into(&mut stats.audio_codec);
                        channels.clone_into(&mut stats.audio_channels);
                        stats.audio_sample_rate = audio.sample_rate.map(i64::from);
                        stats.audio_bitrate = audio.bitrate.map(|v| v as f64);
                    }
                    _ => {}
                }
            }
            if matches!(ev, SessionEvent::Seek | SessionEvent::QueueOverflow) {
                // A seek or lost events break continuity with earlier position samples.
                timeline_interrupted = true;
                saw_position = None;
                advanced_while_playing = false;
            }
            let mut ended_now = false;
            if matches!(ev, SessionEvent::QueueOverflow) {
                // A resync invalidates pending pause acknowledgements and can
                // also recover a lost FILE_LOADED or END_FILE for this entry.
                resynced = true;
                refresh_tracks = true;
                changes.other_session_changed = true;
                // The same snapshot can already be at EOF, even when it also
                // recovers FILE_LOADED. There may be no later property event.
                ended_now = self.session.state().ended;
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
                        changes.seek_settled = true;
                    }
                }
                SessionEvent::StepObserved { .. }
                    if matches!(seek_before, SeekStatus::LandingStep(_))
                        && self.session.state().seek_status == SeekStatus::Settled =>
                {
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
                SessionEvent::Ended(true) => ended_now = true,
                SessionEvent::Audio(_) => changes.audio_track_changed = true,
                SessionEvent::SubtitleTrack(_) => changes.subtitle_track_changed = true,
                SessionEvent::TracksChanged => refresh_tracks = true,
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
                    self.progress_flush_pending = false;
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
            if ended_now {
                // A later reply in the same drain cannot authorize a previous EOF.
                playing_at_eof.get_or_insert(
                    !pause_pending && (!paused || self.eof_advance_guard.backend_pause),
                );
            }
        }
        let saw_ended_now = playing_at_eof.is_some();
        // A track-list refresh can recover lost aid/sid events. A resync
        // invalidates subtitle content grants even if the same ID survived.
        let selected = |session: &S, kind| {
            session
                .selected_track(kind)
                .map(|track| (track.id, track.external))
        };
        let audio_before = refresh_tracks.then(|| selected(&self.session, TrackKind::Audio));
        let sub_before = (refresh_tracks && self.deferred_osd.sub)
            .then(|| selected(&self.session, TrackKind::Sub));
        self.session.flush_deferred();
        changes.audio_track_changed |=
            audio_before.is_some_and(|before| before != selected(&self.session, TrackKind::Audio));
        let subtitle_selected = changes.subtitle_track_changed
            || sub_before.is_some_and(|before| before != selected(&self.session, TrackKind::Sub));
        changes.subtitle_track_changed |= refresh_tracks;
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
        if changes.loaded_or_reconfigured || changes.subtitle_track_changed {
            self.bump_all_subtitle_track_revisions();
        }
        if self.session.state().is_live != was_live
            || self.session.state().duration != previous_duration
        {
            clock_changed = true;
            changes.duration_changed = true;
        }

        let kind = self.session.kind();
        changes.media_kind = kind;
        // Settle the old receipt before enforcing the yielded load. A late
        // unpause may arrive independently of Loaded; a failed request must
        // not create a phantom acknowledgment or retry itself indefinitely.
        let state = self.session.state();
        let pause_resolved = pause_receipt.is_some() && state.pause_receipt.is_none();
        if state.pause_receipt.is_none() {
            let interrupted = resynced || pause_failed;
            let observed = pause_resolved || state.paused != was_paused;
            if self.playback_claim.is_unpause_pending()
                && (interrupted
                    || (!state.paused && (saw_unpaused_now || observed))
                    || (saw_ended_now && state.ended))
            {
                self.playback_claim = PlaybackClaimState::Active;
            }
            if interrupted
                || (state.paused && (saw_paused_true || observed))
                || (saw_paused_true && self.load_is_yielded())
            {
                self.playback_claim.acknowledge_pause();
            }
        }
        let current_source = !media_load_pending && !scoped_released;
        let source_ready = current_source && last_error.is_none();
        if self.load_is_yielded()
            && source_ready
            && (changes.loaded_or_reconfigured || saw_unpaused_now || resynced)
        {
            self.yield_playback(false);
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

        // A final position or EOF may be queued before a sibling's pause is
        // acknowledged. Neither should restart this window behind the user's back.
        let allow_advance = source_ready && !was_yielded;
        let suppress_folder_skip = !allow_advance
            || scrub_seeking
            || self.eof_advance_guard.is_active()
            || timeline_interrupted
            || was_paused
            || was_ended
            || saw_ended_now
            || on_eof.is_loop_file();
        // An older Seek can arrive while the latest command is still pending.
        // Only the transport's settled samples can cross an outro or release a scrub.
        let settled_position = saw_position.filter(|_| position_settled);
        self.apply_folder_skip(settled_position, suppress_folder_skip, now);

        // A reply or overflow resync retires the pause receipt. An explicit
        // Play during a frame step can leave pause=no unchanged throughout.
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
        if let Some(playing) = playing_at_eof
            && !was_ended
            && source_ready
            && ended
        {
            let valid_av = matches!(kind, Some(Kind::Video | Kind::Audio))
                && !self.session.state().is_live
                && duration.is_finite()
                && duration > 0.0;
            let suppressed = !playing || self.eof_advance_guard.is_active();
            self.eof_advance_guard.on_eof_absorbed(scrub_seeking);
            if allow_advance && valid_av && !loop_file && !suppressed && on_eof.auto_advances() {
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
        if subtitle_selected && self.deferred_osd.sub {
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

        let error_code = last_error.filter(|_| current_source);
        if error_code.is_some() {
            self.pending_subtitles.clear();
            self.clear_playback_claim();
            self.reset_transient_media_state();
            now_playing_updated = self.poll_now_playing(true, now);
            changes.error_surfaced = true;
        }

        let now_actively_playing =
            is_actively_playing(kind, self.session.is_loaded(), self.session.state());
        let became_actively_playing =
            !was_actively_playing && now_actively_playing && allow_advance;
        // A pause can arrive before a queued seek or frame step lands.
        // Persist once, after the final position or a rejected command.
        let needs_flush = source_ready
            && !ended
            && (self.progress_flush_pending || became_paused || changes.seek_settled);
        let should_flush_progress = needs_flush
            && !scrub_seeking
            && self.session.state().seek_status == SeekStatus::Settled;
        self.progress_flush_pending = needs_flush && !should_flush_progress;

        PlaybackEventReport {
            changes,
            media_open_confirmed: false,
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

    fn reset_transient_media_state(&mut self) {
        self.forget_folder_skip();
        self.deferred_osd.clear();
        self.speed_ramp = None;
        self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        self.eof_advance_guard.reset();
        self.progress_flush_pending = false;
    }

    /// Starts a local path or multi-file queue preparation, advancing `load_generation`.
    pub fn begin_local_load(&mut self, pending_path: Option<PathBuf>) -> u64 {
        self.begin_uri_load(pending_path.map(MediaUri::Local), MediaOpenIntent::Select)
    }

    /// Starts a local or archive media preparation, advancing `load_generation`.
    pub fn begin_uri_load(
        &mut self,
        pending_uri: Option<MediaUri>,
        intent: MediaOpenIntent,
    ) -> u64 {
        self.begin_load(pending_uri.map(|uri| (uri, intent)), false)
    }

    /// Starts a direct remote HTTP/HTTPS load, immediately marking `loading_visible` true.
    pub fn begin_remote_load(&mut self) -> u64 {
        self.begin_load(None, true)
    }

    /// Starts an asynchronous plugin stream resolve with no local preparation.
    pub fn begin_plugin_resolve(&mut self) -> u64 {
        self.begin_load(None, true)
    }

    fn begin_load(&mut self, local: Option<(MediaUri, MediaOpenIntent)>, external: bool) -> u64 {
        self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        self.advance_load(false);
        self.load.pending_local = local;
        self.load.loading_visible = external;
        if external {
            self.load.failed_photo = None;
        }
        self.load.generation
    }

    /// A commit keeps the preparation's subtitle and yield intent. Superseding,
    /// cancelling or stopping that load invalidates both, but a pending pause
    /// receipt still belongs to the currently playing session.
    fn advance_load(&mut self, commit: bool) {
        let prev = self.load.generation;
        self.load.generation = prev.wrapping_add(1);
        self.load.loading_visible = false;
        self.load.pending_local = None;
        if commit {
            self.pending_subtitles.advance(prev, self.load.generation);
        } else {
            self.pending_subtitles.clear();
        }
        if let PlaybackClaimState::Yielded {
            load_generation,
            awaiting_pause_ack,
        } = self.playback_claim
        {
            self.playback_claim = PlaybackClaimState::yielded(
                (commit && load_generation == Some(prev)).then_some(self.load.generation),
                awaiting_pause_ack,
            );
        }
    }

    /// Cancels any pending local/archive/remote/plugin media load state and invalidates its `load_generation`.
    pub fn cancel_in_flight_load(&mut self, had_external_load: bool) -> bool {
        if self.load.pending_local.is_none() && !had_external_load {
            return false;
        }
        self.advance_load(false);
        true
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
    ) -> Option<MediaOpenIntent> {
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
        self.advance_load(true);
        self.load.failed_photo = None;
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
        self.bump_all_subtitle_track_revisions();
        self.load.failed_photo = None;
        self.load.pending_photo_actual =
            self.session.kind() == Some(Kind::Photo) && photo_default == PhotoDefault::Actual;
        self.cached_stats = None;
        if self.load_is_yielded() && self.is_timed_media() {
            // A receipt belonging to the previous item cannot pause its replacement.
            self.playback_claim.acknowledge_pause();
            self.yield_playback(false);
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
        self.advance_load(false);
        self.load.committed_generation = self.load.generation;
        self.load.pending_photo_actual = false;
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
            self.bump_all_subtitle_track_revisions();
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
