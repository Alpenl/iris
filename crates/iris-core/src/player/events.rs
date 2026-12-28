//! Stateful application of backend [`SessionEvent`] updates via [`PlayerMachine`]
//! and overflow resync.

use serde_json::json;

use crate::logging;
use crate::settings::{
    DEFAULT_MAX_VOLUME, MAX_AUDIO_DELAY, MAX_SPEED, MAX_SUB_DELAY, MAX_SUB_POS, MIN_SPEED,
    MIN_SUB_POS,
};

use super::machine::{EnhancementView, LoadedTransport, MediaSourceState, MpvOp};
use super::model::{
    PlayerActionError, ScreenshotCompletion, SeekStatus, SessionEvent, SubtitleSlot,
};
use super::{Session, backend, scoped};

// Property-change notifications can still describe the previous file at FILE_LOADED.
// Read a complete pair from one property family or leave both dimensions unknown.
fn loaded_dimensions(mut read: impl FnMut(&str) -> Option<f64>) -> (i64, i64) {
    for (w, h) in [
        ("video-params/w", "video-params/h"),
        ("width", "height"),
        ("video-out-params/dw", "video-out-params/dh"),
        ("dwidth", "dheight"),
    ] {
        if let (Some(w), Some(h)) = (read(w), read(h))
            && w.is_finite()
            && h.is_finite()
            && w >= 1.
            && h >= 1.
        {
            return (w.round() as i64, h.round() as i64);
        }
    }
    (0, 0)
}

impl Session {
    pub fn apply(&mut self, event: &SessionEvent) {
        // Ordinary seeks advance the stream at submission. A conditional
        // step only invalidates guest reads once mpv actually starts a seek.
        if matches!(event, SessionEvent::Seek)
            && matches!(self.state().seek_status, super::SeekStatus::Stepping(_))
            && let Some(playback) = self.machine.source.scoped_playback()
            && let Err(err) = playback.stream.advance_seek()
        {
            log::warn!("advancing scoped playback after a step failed: {err:#}");
        }
        let advancing_frame = self.machine.state.seek_status.advancing_frame();
        // The reducer translates mpv's native chapter before matching receipts.
        if !matches!(event, SessionEvent::Chapter(_)) {
            self.machine.state.observe_transport(event);
        }
        let prev_hwdec =
            matches!(event, SessionEvent::Hardware(_)).then(|| self.machine.state.hwdec.clone());
        let was_loaded = self.is_loaded();

        let mut plugin_reply_done = false;
        if let SessionEvent::CommandReply { id, error } = event {
            // mpv acknowledges sub-seek even when there is no next cue. It
            // runs queued seeks before publishing property observations at
            // the end of its playloop. A fresh observer after the reply gives
            // us that boundary even if no seek occurs. The ordinary
            // time-pos and pause observers precede it in registration order.
            let status = self.machine.state.seek_status;
            if status.step_receipt() == Some(*id)
                && let Err(err) = self.mpv.observe_property(
                    backend::STEP_OBSERVER_BASE + *id,
                    if status.advancing_frame() {
                        "pause"
                    } else {
                        "seeking"
                    },
                    iris_mpv::Format::Flag,
                )
            {
                self.machine.state.seek_status = super::SeekStatus::Settled;
                log::warn!("observing step completion failed: {err:#}");
            }
            for item in self.machine.take_barrier_screenshots(*id) {
                let resolved_err = if *error < 0 {
                    Some(*error)
                } else if item
                    .path
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
                {
                    None
                } else {
                    Some(-1)
                };
                self.machine
                    .push_completed_screenshot(ScreenshotCompletion {
                        id: item.id,
                        path: item.path,
                        error: resolved_err,
                    });
            }
            self.enhancements
                .retired_luts
                .retain(|(rid, _)| *rid != *id);
            plugin_reply_done = self.enhancements.tracks.reply(
                &self.mpv,
                self.machine.source.entry_id(),
                was_loaded,
                *id,
                *error,
            );
        }

        if let SessionEvent::SourceRotation(v) = event {
            self.visual.source_rotation = v.rem_euclid(360) as u16;
        }
        if matches!(event, SessionEvent::Loaded) {
            self.enhancements.tracks.loaded();
            self.enhancements.loading_luts.clear();
        }
        if matches!(event, SessionEvent::QueueOverflow) {
            self.resync_after_overflow(advancing_frame);
            return;
        }
        if let SessionEvent::Error(code) = event {
            self.set_audio_analysis_mode(super::AudioAnalysisMode::Off);
            self.fail_current_playback(Some(*code));
            return;
        }

        let enh_view = EnhancementView {
            has_pending_plugin_adds: self.enhancements.tracks.has_pending_adds(),
            plugin_reply_done,
            has_any_plugin_tracks: self.enhancements.tracks.has_any_tracks(),
            has_timeline_owner: self.enhancements.timeline_owner.is_some(),
        };
        let previous_track = self.state().audio_track_revision;
        let (ops, reattach) = self.machine.reduce_event(event, enh_view);
        if self.state().audio_track_revision != previous_track {
            // Refresh below must never inherit authorization from a previous selection.
            self.analysis_mode = super::AudioAnalysisMode::Off;
        }

        if let SessionEvent::Hardware(v) = event
            && let Some(prev_hwdec) = prev_hwdec
            && prev_hwdec != *v
            && was_loaded
        {
            logging::event(
                logging::EventLevel::Info,
                "player",
                "hwdec_changed",
                json!({
                    "from": prev_hwdec,
                    "to": v,
                }),
            );
        }
        if matches!(
            event,
            SessionEvent::AudioParameters { .. }
                | SessionEvent::Audio(_)
                | SessionEvent::Paused(_)
                | SessionEvent::Buffering(_)
                | SessionEvent::Ended(_)
                | SessionEvent::Loaded
        ) {
            self.refresh_audio_analysis();
        }
        if matches!(event, SessionEvent::Position(_)) {
            self.update_plugin_chapter();
        }

        let _ = self.run_ops(ops);
        if matches!(event, SessionEvent::Loaded) && self.is_loaded() {
            // mpv applies per-file defaults after `loadfile` returns. Restore
            // the global processing settings only after the corresponding
            // Loaded event so the new media cannot overwrite them during the
            // handoff.
            self.restore_audio_processing_after_load();
            self.restore_video_eq_after_load();
            self.restore_subtitle_options_after_load();
            self.apply_restored_photo_vf_if_needed();
        }
        for track in reattach {
            if track.is_live()
                && let Err(err) = self.attach_plugin_track(track)
            {
                log::warn!("reattaching plugin track after GPU reset failed: {err:#}");
            }
        }
    }

    fn set_numeric_property(&mut self, name: &str, value: f64) -> anyhow::Result<()> {
        let slot = match name {
            "speed" => &mut self.adjustments.speed,
            "sub-delay" => &mut self.adjustments.sub_delay,
            "audio-delay" => &mut self.adjustments.audio_delay,
            _ => return Ok(self.mpv.set_property_f64_async(name, value)?),
        };
        let receipt = self.receipts.next()?;
        self.mpv.set_property_f64_with_reply(receipt, name, value)?;
        *slot = Some(receipt);
        Ok(())
    }

    fn set_subtitle_track(&mut self, slot: SubtitleSlot, id: Option<i64>) -> anyhow::Result<()> {
        let (name, pending) = match slot {
            SubtitleSlot::Primary => ("sid", &mut self.adjustments.primary_track),
            SubtitleSlot::Secondary => ("secondary-sid", &mut self.adjustments.secondary_track),
        };
        let value = id.map(|v| v.to_string());
        let receipt = self.receipts.next()?;
        self.mpv
            .command_with_reply(receipt, &["set", name, value.as_deref().unwrap_or("no")])?;
        *pending = Some(receipt);
        Ok(())
    }

    pub(in crate::player) fn run_ops(&mut self, ops: Vec<MpvOp>) -> anyhow::Result<()> {
        let mut first_err: Option<anyhow::Error> = None;
        for op in ops {
            let res: anyhow::Result<()> = match op {
                MpvOp::CommandAsync(args) => {
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    self.mpv.command_async(&refs).map_err(Into::into)
                }
                MpvOp::CommandWithReply { receipt, args } => {
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    match self.mpv.command_with_reply(receipt, &refs) {
                        Ok(()) => Ok(()),
                        Err(err) => {
                            if let MediaSourceState::Loaded {
                                transport: LoadedTransport::PluginScoped { in_flight_adds, .. },
                                ..
                            } = &mut self.machine.source
                                && in_flight_adds.remove(&receipt)
                            {
                                log::warn!("could not attach scoped media track: {err}");
                                Ok(())
                            } else {
                                Err(err.into())
                            }
                        }
                    }
                }
                MpvOp::ScreenshotWithReply {
                    receipt,
                    path,
                    flags,
                } => match self
                    .mpv
                    .command_with_reply(receipt, &["screenshot-to-file", &path, flags])
                {
                    Ok(()) => Ok(()),
                    Err(err) => {
                        self.machine.rollback_pending_screenshot(receipt);
                        Err(err.into())
                    }
                },
                MpvOp::AddLocalSubtitle { path, mode } => {
                    let result = self.mpv.command(&["sub-add", &path, mode]);
                    if result.is_err() {
                        self.machine.rollback_pending_external_subtitle(&path);
                    }
                    result.map_err(|error| {
                        anyhow::Error::new(PlayerActionError::SubtitleLoadFailed).context(error)
                    })
                }
                MpvOp::SetPropertyString { name, value } => self
                    .mpv
                    .set_property_string(&name, &value)
                    .map_err(Into::into),
                MpvOp::SetSubtitleTrack(slot, id) => self.set_subtitle_track(slot, id),
                MpvOp::SetSpeed(speed) => self
                    .set_numeric_property("speed", speed)
                    .map(|()| self.machine.state.speed = speed),
                MpvOp::SetPropertyF64Async { name, value } => {
                    self.set_numeric_property(&name, value)
                }
                MpvOp::RestoreAttachmentPolicy => {
                    let r = scoped::restore_attachment_policy(&self.mpv);
                    if r.is_err() {
                        log::error!("could not restore scoped attachment policy");
                    }
                    r
                }
                MpvOp::DisableHlsPolicy => {
                    let _ = backend::disable_hls_policy(&self.mpv);
                    Ok(())
                }
                MpvOp::SyncVideoSize => {
                    self.apply_video_size(self.mpv.video_output_size());
                    Ok(())
                }
                MpvOp::SyncVideoParams => {
                    self.sync_video_params();
                    Ok(())
                }
                MpvOp::QueryDurationIfMissing => {
                    let queried_dur = if self.machine.state.duration <= 0. {
                        self.mpv
                            .get_property_f64("duration")
                            .ok()
                            .filter(|v| v.is_finite() && *v > 0.)
                    } else {
                        None
                    };
                    let queried_seekable = if self.machine.seekable().is_none() {
                        self.mpv
                            .get_property_string("seekable")
                            .ok()
                            .map(|s| s == "yes" || s == "true")
                    } else {
                        None
                    };
                    let live_ops = self
                        .machine
                        .sync_queried_live_state(queried_dur, queried_seekable);
                    if !live_ops.is_empty() {
                        let _ = self.run_ops(live_ops);
                    }
                    Ok(())
                }
                MpvOp::RefreshTracks => {
                    self.refresh_tracks();
                    Ok(())
                }
                MpvOp::RefreshChapters => {
                    self.refresh_chapters();
                    Ok(())
                }
                MpvOp::RefreshTags => {
                    self.refresh_tags();
                    Ok(())
                }
                MpvOp::InstallTimelineOwner(owner) => {
                    self.enhancements.timeline_owner = Some(owner);
                    self.update_plugin_chapter();
                    Ok(())
                }
                MpvOp::LogLoaded => {
                    let video_codec = self
                        .mpv
                        .get_property_string("video-format")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| self.mpv.get_property_string("video-codec").ok())
                        .unwrap_or_default();
                    let audio_codec = self
                        .mpv
                        .get_property_string("audio-codec-name")
                        .unwrap_or_default();
                    let (width, height) =
                        loaded_dimensions(|prop| self.mpv.get_property_f64(prop).ok());
                    logging::event(
                        logging::EventLevel::Info,
                        "player",
                        "media_loaded",
                        json!({
                            "kind": self.kind().map(|k| format!("{k:?}")),
                            "width": width,
                            "height": height,
                            "duration_s": self.machine.state.duration,
                            "hwdec": self.machine.state.hwdec,
                            "video_codec": video_codec,
                            "audio_codec": audio_codec,
                            "is_live": self.machine.state.is_live,
                        }),
                    );
                    Ok(())
                }
                MpvOp::LogError(code) => {
                    self.log_media_error(code);
                    Ok(())
                }
            };
            if let Err(err) = res
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn log_media_error(&self, code: i32) {
        logging::event(
            logging::EventLevel::Error,
            "player",
            "media_error",
            json!({
                "code": code,
                "kind": self.kind().map(|k| format!("{k:?}")),
                "time_pos_s": self.machine.state.time_pos,
                "duration_s": self.machine.state.duration,
                "hwdec": self.machine.state.hwdec,
                "is_live": self.machine.state.is_live,
            }),
        );
    }

    fn fail_current_playback(&mut self, error_code: Option<i32>) {
        if let Some(code) = error_code {
            self.log_media_error(code);
        }
        let snapshot = self.snapshot_failed_enhancements();
        let extra_rotate = self.visual.extra_rotate;
        self.retire_active_lut();
        self.enhancements.loading_luts.clear();
        self.enhancements.tracks.on_end_file();
        self.visual.reset_media();
        self.machine.transition_to_failed(snapshot, extra_rotate);
        match &self.machine.source {
            MediaSourceState::Failed {
                transport: super::machine::FailedTransport::StoppedRemote { .. },
                ..
            } => {
                self.event_pump.set_relay(Default::default());
            }
            MediaSourceState::Idle => {
                self.event_pump.set_relay(Default::default());
                self.event_pump.set_scoped(scoped::empty_scoped());
            }
            _ => {}
        }
    }

    fn sync_video_params(&mut self) {
        self.apply_video_size(self.mpv.video_output_size());
        let i64_prop = |name: &str| {
            self.mpv
                .get_property_string(name)
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
        };
        if let Some(r) = i64_prop("video-out-params/rotate") {
            self.machine.state.rotation = r;
        }
        if let Some(r) = i64_prop("video-dec-params/rotate") {
            self.visual.source_rotation = r.rem_euclid(360) as u16;
        }
        if let Ok(hw) = self.mpv.get_property_string("hwdec-current") {
            self.machine.state.hwdec = hw;
        }
        if let Some(codec) = self
            .mpv
            .get_property_string("video-format")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.mpv
                    .get_property_string("video-codec")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
        {
            self.machine.state.video_codec = codec;
        }
    }

    fn reconcile_retired_luts_after_overflow(&mut self) {
        if self.enhancements.retired_luts.is_empty() {
            return;
        }
        match self.receipts.next().and_then(|receipt| {
            self.mpv
                .command_with_reply(receipt, &["ignore"])
                .map(|()| receipt)
                .map_err(anyhow::Error::from)
        }) {
            Ok(barrier) => {
                for (receipt, _) in &mut self.enhancements.retired_luts {
                    *receipt = barrier;
                }
            }
            Err(err) => {
                log::debug!("mpv overflow lut barrier fallback: {err}");
                for (_, lut) in self.enhancements.retired_luts.drain(..) {
                    self.enhancements.loading_luts.push(lut);
                }
            }
        }
    }

    fn reconcile_pending_screenshots_after_overflow(&mut self) {
        if !self.machine.has_pending_screenshots() {
            return;
        }
        match self.receipts.next().and_then(|receipt| {
            self.mpv
                .command_with_reply(receipt, &["ignore"])
                .map(|()| receipt)
                .map_err(anyhow::Error::from)
        }) {
            Ok(barrier) => {
                self.machine.rebind_pending_screenshots_to_barrier(barrier);
            }
            Err(err) => {
                log::debug!("mpv overflow screenshot barrier fallback: {err}");
                self.machine.fail_all_pending_screenshots(-1);
            }
        }
    }

    fn resync_after_overflow(&mut self, advancing_frame: bool) {
        // Lost events may include a round-trip to another track. The current
        // aid alone cannot prove continuity of the user's grant.
        self.machine.reset_audio_track();
        self.set_audio_analysis_mode(super::AudioAnalysisMode::Off);
        self.reconcile_retired_luts_after_overflow();
        self.reconcile_pending_screenshots_after_overflow();
        if self.machine.opening_local_photo() {
            // Neither dimensions nor seeking=false confirm a first frame. Give
            // any queued restart a chance to win, without blocking on the
            // decoder. An accepted asynchronous command guarantees a reply.
            if let Err(err) = self
                .machine
                .fence_photo_restart()
                .and_then(|ops| self.run_ops(ops))
            {
                log::warn!("could not fence photo restart after overflow: {err}");
                self.fail_current_playback(Some(-1));
            }
            return;
        }
        let Some(expected_id) = self.machine.source.entry_id() else {
            self.enhancements
                .tracks
                .reconcile_after_overflow(&self.mpv, None);
            return;
        };
        let active_id = backend::active_playlist_entry_id(&self.mpv);
        if active_id != Some(expected_id) {
            if self
                .mpv
                .get_property_string("idle-active")
                .is_ok_and(|s| s == "yes")
            {
                self.fail_current_playback(None);
            }
            self.enhancements
                .tracks
                .reconcile_after_overflow(&self.mpv, None);
            return;
        }
        self.enhancements
            .tracks
            .reconcile_after_overflow(&self.mpv, Some(expected_id));
        self.machine.state.audio = self.mpv.get_property_string("aid").unwrap_or_default();
        self.machine.state.audio_parameters =
            super::audio::read_parameters(&self.mpv).unwrap_or_default();
        if let MediaSourceState::Loaded {
            transport: LoadedTransport::PluginScoped { in_flight_adds, .. },
            ..
        } = &mut self.machine.source
        {
            in_flight_adds.clear();
        }
        self.sync_video_params();
        let f64_prop = |name: &str| {
            self.mpv
                .get_property_f64(name)
                .ok()
                .filter(|v| v.is_finite())
        };
        let flag_prop = |name: &str| match self.mpv.get_property_string(name).ok()?.as_str() {
            "yes" | "true" => Some(true),
            "no" | "false" => Some(false),
            _ => None,
        };
        if let Some(v) = f64_prop("time-pos") {
            self.machine.state.time_pos = v.max(0.);
        }
        if let Some(v) = f64_prop("duration") {
            self.machine.state.duration = v.max(0.);
        }
        let queried_seekable = flag_prop("seekable");
        let paused = flag_prop("pause");
        let ended = flag_prop("eof-reached");
        // A forward step temporarily plays this entry. Drop every old receipt,
        // but keep waiting for its automatic pause until Play or a seek takes
        // over. Otherwise the transient pause=no would claim sibling playback.
        if advancing_frame && paused == Some(false) && ended == Some(false) {
            self.machine.state.seek_status = SeekStatus::AwaitingFramePause;
        }
        if let Some(v) = paused {
            self.machine.state.paused = v;
            if !v {
                self.machine.set_eof_paused(false);
            }
        }
        if let Some(v) = ended {
            self.machine.state.ended = v;
            if v {
                self.machine.set_eof_paused(true);
            }
        }
        if let Some(v) = f64_prop("volume") {
            let max = self.machine.state.max_volume.max(DEFAULT_MAX_VOLUME);
            self.machine.state.volume = super::model::mpv_volume_to_ui(v).clamp(0., max);
        }
        if let Some(v) = flag_prop("mute") {
            self.machine.state.muted = v;
        }
        if let Some(v) = f64_prop("speed") {
            self.machine.state.speed = v.clamp(MIN_SPEED, MAX_SPEED);
        }
        if let Some(v) = flag_prop("paused-for-cache") {
            self.machine.state.buffering = v;
        }
        self.machine.state.cache_end = f64_prop("demuxer-cache-time").filter(|v| *v > 0.);
        self.machine.state.ab_start = f64_prop("ab-loop-a").filter(|v| *v >= 0.);
        self.machine.state.ab_end = f64_prop("ab-loop-b").filter(|v| *v >= 0.);
        match self.mpv.get_property_string("secondary-sid") {
            Ok(v) if v != "no" => self.machine.state.secondary_sub = v,
            Ok(_) => self.machine.state.secondary_sub.clear(),
            Err(_) => {}
        }
        if let Some(v) = f64_prop("sub-delay") {
            self.machine.state.sub_delay = v.clamp(-MAX_SUB_DELAY, MAX_SUB_DELAY);
        }
        if let Some(v) = f64_prop("audio-delay") {
            self.machine.state.audio_delay = v.clamp(-MAX_AUDIO_DELAY, MAX_AUDIO_DELAY);
        }
        if let Some(v) = f64_prop("sub-pos") {
            self.machine.state.sub_pos = (v.round() as i64).clamp(MIN_SUB_POS, MAX_SUB_POS);
        }
        if let Some(v) = f64_prop("secondary-sub-pos") {
            self.machine.state.secondary_sub_pos =
                (v.round() as i64).clamp(MIN_SUB_POS, MAX_SUB_POS);
        }
        if let Ok(v) = self.mpv.get_property_string("loop-file") {
            self.machine.state.loop_file = v == "inf" || v == "yes";
        }
        if !self.machine.subs_withheld() {
            if let Some(v) = flag_prop("sub-visibility") {
                self.machine.state.subs_visible = v;
            }
            if let Some(v) = flag_prop("secondary-sub-visibility") {
                self.machine.state.secondary_subs_visible = v;
            }
        }
        let text_prop = |name| {
            let text = self.mpv.get_property_string(name).ok()?;
            super::model::bound_sub_text(&text)
        };
        self.machine.state.current_sub_text = text_prop("sub-text");
        self.machine.state.secondary_sub_text = text_prop("secondary-sub-text");
        if !self.is_loaded()
            && active_id.is_some()
            && (self.machine.state.duration > 0.
                || self.machine.state.video_size.0 > 0
                || flag_prop("seeking") == Some(false))
        {
            self.enhancements.tracks.loaded();
            self.enhancements.loading_luts.clear();
            let (ops, reattach) = self.machine.promote_opening_to_loaded();
            let _ = self.run_ops(ops);
            if self.is_loaded() {
                self.restore_audio_processing_after_load();
                self.restore_video_eq_after_load();
                self.restore_subtitle_options_after_load();
                self.apply_restored_photo_vf_if_needed();
            }
            for track in reattach {
                if track.is_live()
                    && let Err(err) = self.attach_plugin_track(track)
                {
                    log::warn!("reattaching plugin track after overflow failed: {err:#}");
                }
            }
        }
        self.update_plugin_chapter();
        let live_ops = self.machine.sync_queried_live_state(None, queried_seekable);
        let _ = self.run_ops(live_ops);
        let sub_ops = self.machine.drain_deferred_local_subs(
            self.enhancements.tracks.has_pending_adds(),
            self.enhancements.tracks.has_any_tracks(),
        );
        let _ = self.run_ops(sub_ops);
        if let MediaSourceState::Loaded { dirty, .. } = &mut self.machine.source {
            dirty.tracks = true;
            dirty.chapters = true;
            dirty.tags = true;
        }
    }
}

#[test]
fn loaded_dimensions_never_mix_partial_or_invalid_properties() {
    assert_eq!(
        loaded_dimensions(|key| match key {
            "width" => Some(960.),
            "dheight" => Some(540.),
            _ => None,
        }),
        (0, 0)
    );
    assert_eq!(
        loaded_dimensions(|key| match key {
            "video-params/w" => Some(f64::NAN),
            "video-params/h" => Some(540.),
            "width" => Some(540.),
            "height" => Some(960.),
            _ => None,
        }),
        (540, 960)
    );
    assert_eq!(loaded_dimensions(|_| None), (0, 0));
}

#[test]
fn loaded_event_restores_global_video_eq_after_media_promotion() {
    use std::time::{Duration, Instant};

    let mut session = Session::new_headless(true).unwrap();
    session.begin_test_video(1, "file:///eq-regression.mp4", true);
    session.machine.state.eq_brightness = 12;
    session.machine.state.eq_contrast = -8;
    session.machine.state.eq_saturation = 25;
    session.machine.state.eq_gamma = -4;

    session.apply(&SessionEvent::Loaded);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let values = [
            session.mpv.get_property_f64("brightness").ok(),
            session.mpv.get_property_f64("contrast").ok(),
            session.mpv.get_property_f64("saturation").ok(),
            session.mpv.get_property_f64("gamma").ok(),
        ];
        if values == [Some(12.), Some(-8.), Some(25.), Some(-4.)] {
            session.shutdown();
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let values = [
        session.mpv.get_property_f64("brightness").ok(),
        session.mpv.get_property_f64("contrast").ok(),
        session.mpv.get_property_f64("saturation").ok(),
        session.mpv.get_property_f64("gamma").ok(),
    ];
    session.shutdown();
    assert_eq!(values, [Some(12.), Some(-8.), Some(25.), Some(-4.)]);
}

#[test]
fn loaded_event_restores_persistent_audio_eq_after_media_promotion() {
    use std::time::{Duration, Instant};

    use crate::settings::AudioEqPreset;

    let mut session = Session::new_headless(true).unwrap();
    session.begin_test_video(1, "file:///audio-eq-regression.mp4", true);
    session.machine.state.audio_eq_preset = AudioEqPreset::Voice;

    session.apply(&SessionEvent::Loaded);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if session
            .mpv
            .get_property_string("af")
            .is_ok_and(|value| value.contains("equalizer"))
        {
            session.shutdown();
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let filter = session.mpv.get_property_string("af").ok();
    session.shutdown();
    assert!(filter.is_some_and(|value| value.contains("equalizer")));
}

#[test]
fn loaded_event_restores_subtitle_scale_and_position_after_media_promotion() {
    use std::time::{Duration, Instant};

    let mut session = Session::new_headless(true).unwrap();
    session.begin_test_video(1, "file:///subtitle-regression.mkv", true);
    session.set_sub_scale(1.4);
    session.machine.state.sub_pos = 135;
    session.machine.state.secondary_sub_pos = 35;
    session.apply(&SessionEvent::Loaded);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let scale = session.mpv.get_property_f64("sub-scale").ok();
        let position = session.mpv.get_property_f64("sub-pos").ok();
        let secondary_position = session.mpv.get_property_f64("secondary-sub-pos").ok();
        if scale.is_some_and(|value| (value - 1.4).abs() < 0.001)
            && position.is_some_and(|value| (value - 135.).abs() < 0.5)
            && secondary_position.is_some_and(|value| (value - 35.).abs() < 0.5)
        {
            session.shutdown();
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let scale = session.mpv.get_property_f64("sub-scale").ok();
    let position = session.mpv.get_property_f64("sub-pos").ok();
    let secondary_position = session.mpv.get_property_f64("secondary-sub-pos").ok();
    session.shutdown();
    assert!(scale.is_some_and(|value| (value - 1.4).abs() < 0.001));
    assert!(position.is_some_and(|value| (value - 135.).abs() < 0.5));
    assert!(secondary_position.is_some_and(|value| (value - 35.).abs() < 0.5));
}

#[test]
fn overflow_preserves_only_the_automatic_frame_pause_until_explicit_play() {
    use std::time::{Duration, Instant};

    use crate::library::Kind;
    use crate::player::Command;

    let dir = crate::test_util::TestDir::new("frame-overflow");
    let path = dir.join("steps.y4m");
    std::fs::write(&path, crate::player::fixtures::tiny_y4m(300)).unwrap();
    let mut session = Session::new_headless(false).unwrap();
    let mut events = session.events().unwrap();
    session
        .load(&path, Some(Kind::Video), None, 0., true)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !session.is_loaded() || session.state().time_pos <= 0. {
        if let Ok(update) = events.try_recv() {
            session.apply_update(&update);
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(Instant::now() < deadline, "clip load timed out");
    }

    // Model the interval before mpv automatically pauses, without racing the
    // frame clock. The live backend supplies the same pause=no snapshot throughout.
    let id = session.receipts.next().unwrap();
    session
        .machine
        .state
        .track_submission(&Command::FrameStep, id);
    session.apply(&SessionEvent::QueueOverflow);
    assert!(!session.state().paused && !session.state().ended);
    assert_eq!(session.state().seek_status, SeekStatus::AwaitingFramePause);
    session.apply(&SessionEvent::StepObserved {
        id,
        waiting_for_pause: false,
    });
    assert_eq!(session.state().seek_status, SeekStatus::AwaitingFramePause);

    session.apply(&SessionEvent::QueueOverflow);
    assert_eq!(session.state().seek_status, SeekStatus::AwaitingFramePause);
    let play = session.receipts.next().unwrap();
    session
        .machine
        .state
        .track_submission(&Command::SetPaused(false), play);
    session.apply(&SessionEvent::QueueOverflow);
    assert!(!session.state().paused && !session.state().ended);
    assert_eq!(session.state().seek_status, SeekStatus::Settled);
    assert!(session.state().pause_receipt.is_none());
    session.shutdown();
}

#[test]
fn request_screenshot_waits_for_mpv_command_reply_before_reporting_completion() {
    use std::time::{Duration, Instant};

    use crate::library::Kind;

    let dir = crate::test_util::TestDir::new("screenshot-reply");
    let clip_path = dir.join("clip.y4m");
    std::fs::write(
        &clip_path,
        format!(
            "YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
            format!("FRAME\n{}", "x".repeat(384)).repeat(5)
        ),
    )
    .unwrap();

    let mut session = Session::new_headless(true).unwrap();
    let mut events = session.events().unwrap();
    session
        .load(&clip_path, Some(Kind::Video), None, 0.0, true)
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while !session.is_loaded() {
        session.drain_test_events(&mut events);
        session.flush_deferred();
        assert!(Instant::now() < deadline, "clip load timed out");
        std::thread::sleep(Duration::from_millis(10));
    }

    let out_path = dir.join("frame.png");
    let receipt = session.request_screenshot(out_path.clone(), false).unwrap();
    assert_ne!(receipt, 0);

    let deadline = Instant::now() + Duration::from_secs(5);
    let completion = loop {
        session.drain_test_events(&mut events);
        session.flush_deferred();
        if let Some(done) = session.take_completed_screenshots().into_iter().next() {
            break done;
        }
        assert!(
            Instant::now() < deadline,
            "screenshot CommandReply timed out"
        );
        std::thread::sleep(Duration::from_millis(10));
    };

    assert_eq!(completion.id, receipt);
    assert_eq!(completion.path, out_path);
    // With `vo=null` (headless), mpv either writes a valid file (error == None) or
    // reports an explicit mpv command error (error == Some(code < 0)) — never hangs.
    if completion.error.is_none() {
        let bytes = std::fs::read(&out_path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    // Invalid destination directory must complete with a negative mpv error code.
    let bad_path = dir.join("missing-dir").join("frame.png");
    let bad_receipt = session.request_screenshot(bad_path.clone(), false).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let bad_completion = loop {
        session.drain_test_events(&mut events);
        session.flush_deferred();
        if let Some(done) = session.take_completed_screenshots().into_iter().next() {
            break done;
        }
        assert!(
            Instant::now() < deadline,
            "bad screenshot CommandReply timed out"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(bad_completion.id, bad_receipt);
    assert_eq!(bad_completion.path, bad_path);
    assert!(bad_completion.error.is_some_and(|code| code < 0));

    session.shutdown();
}

#[test]
fn overflow_resyncs_dual_subtitle_slots_delays_positions_loop_and_respects_withheld_subs() {
    use std::time::{Duration, Instant};

    use crate::library::Kind;

    let dir = crate::test_util::TestDir::new("dual-sub-overflow");
    let path = dir.join("clip.y4m");
    std::fs::write(&path, crate::player::fixtures::tiny_y4m(100)).unwrap();
    let sub1 = dir.join("en.srt");
    let sub2 = dir.join("zh.srt");
    std::fs::write(&sub1, "1\n00:00:00,000 --> 00:00:05,000\nHello\n").unwrap();
    std::fs::write(&sub2, "1\n00:00:00,000 --> 00:00:05,000\n你好\n").unwrap();

    let mut session = Session::new_headless(false).unwrap();
    let mut events = session.events().unwrap();
    session
        .load(&path, Some(Kind::Video), None, 0., false)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !session.is_loaded() {
        if let Ok(update) = events.try_recv() {
            session.apply_update(&update);
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(Instant::now() < deadline, "clip load timed out");
    }

    session
        .mpv
        .command(&["sub-add", sub1.to_str().unwrap(), "select"])
        .unwrap();
    session
        .mpv
        .command(&["sub-add", sub2.to_str().unwrap(), "auto"])
        .unwrap();
    // Mutate properties directly in mpv without draining events to simulate dropped notifications.
    session
        .mpv
        .set_property_string("secondary-sid", "2")
        .unwrap();
    session
        .mpv
        .set_property_string("sub-delay", "1.25")
        .unwrap();
    session
        .mpv
        .set_property_string("audio-delay", "-0.5")
        .unwrap();
    session.mpv.set_property_string("sub-pos", "88").unwrap();
    session
        .mpv
        .set_property_string("secondary-sub-pos", "14")
        .unwrap();
    session.mpv.set_property_string("loop-file", "inf").unwrap();
    session
        .mpv
        .set_property_string("sub-visibility", "no")
        .unwrap();
    session
        .mpv
        .set_property_string("secondary-sub-visibility", "no")
        .unwrap();

    session.apply(&SessionEvent::QueueOverflow);
    assert_eq!(session.state().secondary_sub, "2");
    assert!((session.state().sub_delay - 1.25).abs() < 1e-6);
    assert!((session.state().audio_delay + 0.5).abs() < 1e-6);
    assert_eq!(session.state().sub_pos, 88);
    assert_eq!(session.state().secondary_sub_pos, 14);
    assert!(session.state().loop_file);
    assert!(!session.state().subs_visible);
    assert!(!session.state().secondary_subs_visible);

    // mpv rejects assigning an occupied track even when the command queues
    // successfully. Verify both native slots, including the reverse swap.
    session.flush_deferred();
    session
        .execute(super::Command::SelectSubtitle(Some(999)))
        .unwrap();
    session
        .execute(super::Command::SelectSecondarySubtitle(Some(999)))
        .unwrap();
    assert_eq!(session.selected_track(super::TrackKind::Sub).unwrap().id, 1);
    assert_eq!(session.state().secondary_sub, "2");

    let deadline = Instant::now() + Duration::from_secs(5);
    for (command, primary, secondary) in [
        (super::Command::SelectSubtitle(Some(2)), "2", "1"),
        (super::Command::SelectSecondarySubtitle(Some(2)), "1", "2"),
    ] {
        session.execute(command).unwrap();
        while session.adjustments.primary_track.is_some()
            || session.adjustments.secondary_track.is_some()
        {
            session.drain_test_events(&mut events);
            assert!(Instant::now() < deadline, "subtitle selection timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(session.mpv.get_property_string("sid").unwrap(), primary);
        assert_eq!(
            session.mpv.get_property_string("secondary-sid").unwrap(),
            secondary
        );
    }

    // When `subs_withheld` is active, overflow resync must NOT overwrite user visibility choices.
    session.machine.state.subs_visible = true;
    session.machine.state.secondary_subs_visible = true;
    let ops = session.machine.withhold_subtitles(true);
    let _ = session.run_ops(ops);
    session
        .mpv
        .set_property_string("secondary-sid", "no")
        .unwrap();
    session.mpv.set_property_string("loop-file", "no").unwrap();
    session.apply(&SessionEvent::QueueOverflow);
    assert!(session.state().secondary_sub.is_empty());
    assert!(!session.state().loop_file);
    assert!(session.state().subs_visible);
    assert!(session.state().secondary_subs_visible);

    session.shutdown();
}
