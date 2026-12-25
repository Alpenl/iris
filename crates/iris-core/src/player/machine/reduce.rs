//! Pure event reducers, local subtitle deferral, and update coalescing
//! for [`PlayerMachine`]. Pure command reduction lives in `reduce_commands.rs`.

#[path = "reduce_commands.rs"]
mod reduce_commands;

use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, ensure};

use crate::library::Kind;
use crate::settings::{
    DEFAULT_MAX_VOLUME, MAX_AUDIO_DELAY, MAX_SPEED, MAX_SUB_DELAY, MAX_SUB_POS, MIN_SPEED,
    MIN_SUB_POS,
};

use super::super::enhance::ExternalTrack;
use super::super::model::{ScreenshotCompletion, SessionEvent, SessionUpdate, TrackKind};
use super::super::mpv_path;
use super::{EnhancementView, LoadedTransport, MediaSourceState, MpvOp, PlayerMachine};

pub(in crate::player) type ReduceOutcome = (Vec<MpvOp>, Vec<Arc<dyn ExternalTrack>>);

impl PlayerMachine {
    /// Validates a resolved local subtitle path as UTF-8 and either emits immediate
    /// `sub-add` ops or queues it in `Loaded::deferred_local_subs` while async track
    /// additions remain in flight.
    pub fn queue_or_emit_local_subtitle(
        &mut self,
        resolved: &Path,
        has_pending_plugin_adds: bool,
        has_any_plugin_tracks: bool,
    ) -> Result<Vec<MpvOp>> {
        let utf8 = mpv_path(resolved)?.to_owned();
        let MediaSourceState::Loaded {
            identity,
            transport,
            deferred_local_subs,
            dirty,
            ..
        } = &mut self.source
        else {
            anyhow::bail!("subtitle attachment requires loaded video or audio media");
        };
        ensure!(
            matches!(identity.kind, Kind::Video | Kind::Audio),
            "subtitle attachment requires loaded video or audio media"
        );
        let in_flight_scoped = matches!(
            transport,
            LoadedTransport::PluginScoped { in_flight_adds, .. } if !in_flight_adds.is_empty()
        );
        if in_flight_scoped || has_pending_plugin_adds {
            deferred_local_subs.push(utf8);
            return Ok(Vec::new());
        }
        let restore_policy =
            matches!(transport, LoadedTransport::PluginScoped { .. }) || has_any_plugin_tracks;
        dirty.tracks = true;
        self.state.subs_visible = true;
        let mut ops = local_subtitle_ops(&utf8, restore_policy);
        ops.push(self.sub_visibility_op());
        Ok(ops)
    }

    /// Drains `deferred_local_subs` once all scoped and plugin track adds have settled.
    pub fn drain_deferred_local_subs(
        &mut self,
        has_pending_plugin_adds: bool,
        has_any_plugin_tracks: bool,
    ) -> Vec<MpvOp> {
        if has_pending_plugin_adds {
            return Vec::new();
        }
        let MediaSourceState::Loaded {
            transport,
            deferred_local_subs,
            dirty,
            ..
        } = &mut self.source
        else {
            return Vec::new();
        };
        if matches!(
            transport,
            LoadedTransport::PluginScoped { in_flight_adds, .. } if !in_flight_adds.is_empty()
        ) || deferred_local_subs.is_empty()
        {
            return Vec::new();
        }
        let restore_policy =
            matches!(transport, LoadedTransport::PluginScoped { .. }) || has_any_plugin_tracks;
        let mut ops = Vec::new();
        for sub in std::mem::take(deferred_local_subs) {
            ops.extend(local_subtitle_ops(&sub, restore_policy));
        }
        dirty.tracks = true;
        self.state.subs_visible = true;
        ops.push(self.sub_visibility_op());
        ops
    }

    /// Check the entry before interpreting any lifecycle event. FILE_LOADED
    /// can precede a slow first decode. Synchronous track and size queries
    /// at that point wait on mpv's core lock on the UI thread.
    pub(in crate::player) fn current_event<'a>(
        &self,
        update: &'a SessionUpdate,
    ) -> Option<&'a SessionEvent> {
        // An idle pause observation is only valid while still idle.
        if (update.playlist_entry_id.is_some() || matches!(update.event, SessionEvent::Paused(_)))
            && self.source.entry_id() != update.playlist_entry_id
        {
            return None;
        }
        // Stopping mpv may still deliver untagged dimensions, errors or
        // queue overflow. Only global preferences and receipts survive.
        if matches!(self.source, MediaSourceState::NativePhoto { .. })
            && !matches!(
                update.event,
                SessionEvent::CommandReply { .. }
                    | SessionEvent::AudioDevices(_)
                    | SessionEvent::Volume(_)
                    | SessionEvent::Muted(_)
                    | SessionEvent::Speed(_)
                    | SessionEvent::Paused(_)
                    | SessionEvent::SubPos(_)
                    | SessionEvent::Subtitles(_)
                    | SessionEvent::SecondarySubtitles(_)
            )
        {
            return None;
        }
        let opening_photo = self.opening_local_photo();
        match &update.event {
            SessionEvent::Loaded | SessionEvent::Reconfigured if opening_photo => None,
            SessionEvent::PlaybackRestart => (opening_photo && update.playlist_entry_id.is_some())
                .then_some(&SessionEvent::Loaded),
            event => Some(event),
        }
    }

    #[cfg(test)]
    pub fn reduce_update(
        &mut self,
        update: &SessionUpdate,
        enh: EnhancementView,
    ) -> Option<ReduceOutcome> {
        let event = self.current_event(update)?;
        Some(self.reduce_event(event, enh))
    }

    pub fn reduce_event(&mut self, event: &SessionEvent, enh: EnhancementView) -> ReduceOutcome {
        let mut ops = Vec::new();
        let mut reattach = Vec::new();
        match event {
            SessionEvent::Seek
            | SessionEvent::QueueOverflow
            | SessionEvent::PlaybackRestart
            | SessionEvent::StepObserved { .. } => {}
            SessionEvent::CommandReply { id, error } => {
                if let Some(pos) = self
                    .pending_screenshots
                    .iter()
                    .position(|p| p.barrier_receipt.is_none() && p.id == *id)
                {
                    let pending = self.pending_screenshots.remove(pos);
                    self.completed_screenshots.push(ScreenshotCompletion {
                        id: pending.id,
                        path: pending.path,
                        error: (*error < 0).then_some(*error),
                    });
                }
                let scoped_done = match &mut self.source {
                    MediaSourceState::Loaded {
                        transport: LoadedTransport::PluginScoped { in_flight_adds, .. },
                        ..
                    } => in_flight_adds.remove(id),
                    _ => false,
                };
                if scoped_done || enh.plugin_reply_done {
                    if let MediaSourceState::Loaded { dirty, .. } = &mut self.source {
                        dirty.tracks = true;
                    }
                    ops.extend(self.drain_deferred_local_subs(
                        enh.has_pending_plugin_adds,
                        enh.has_any_plugin_tracks,
                    ));
                }
            }
            SessionEvent::Position(v) => {
                self.state.time_pos = if v.is_finite() { v.max(0.) } else { 0. };
            }
            SessionEvent::Duration(v) => {
                self.state.duration = if v.is_finite() { v.max(0.) } else { 0. };
                ops.extend(self.reconcile_direct_remote_live());
            }
            SessionEvent::Seekable(v) => {
                self.seekable = Some(*v);
                ops.extend(self.reconcile_direct_remote_live());
            }
            SessionEvent::Paused(v) => {
                self.state.paused = *v;
                if !*v {
                    self.set_eof_paused(false);
                }
            }
            SessionEvent::Volume(v) => {
                if v.is_finite() {
                    let max = self.state.max_volume.max(DEFAULT_MAX_VOLUME);
                    self.state.volume = v.clamp(0., max);
                }
            }
            SessionEvent::Muted(v) => self.state.muted = *v,
            SessionEvent::Speed(v) => {
                if v.is_finite() {
                    self.state.speed = v.clamp(MIN_SPEED, MAX_SPEED);
                }
            }
            SessionEvent::Width(v) if *v > 0 => self.state.video_size.0 = *v,
            SessionEvent::Width(_) => {}
            SessionEvent::Height(v) if *v > 0 => self.state.video_size.1 = *v,
            SessionEvent::Height(_) => {}
            SessionEvent::VideoCodec(v) => self.state.video_codec.clone_from(v),
            SessionEvent::Hardware(v) => self.state.hwdec.clone_from(v),
            // While withheld, mpv reports the host's "no", not the user's choice.
            SessionEvent::Subtitles(v) if !self.subs_withheld => self.state.subs_visible = *v,
            SessionEvent::Subtitles(_) => {}
            SessionEvent::SubtitleTrack(v) => {
                if self.state.tracks.is_empty() {
                    if let MediaSourceState::Loaded { dirty, .. } = &mut self.source {
                        dirty.tracks = true;
                    }
                } else {
                    let selected_id = v.parse::<i64>().ok();
                    for t in &mut self.state.tracks {
                        if t.kind == TrackKind::Sub {
                            t.selected = selected_id == Some(t.id);
                        }
                    }
                }
            }
            SessionEvent::SecondarySubtitles(v) => self.state.secondary_subs_visible = *v,
            SessionEvent::SecondarySubtitleTrack(v) => {
                if v == "no" {
                    self.state.secondary_sub.clear();
                } else {
                    self.state.secondary_sub.clone_from(v);
                }
            }
            SessionEvent::SubDelay(v) => {
                if v.is_finite() {
                    self.state.sub_delay = v.clamp(-MAX_SUB_DELAY, MAX_SUB_DELAY);
                }
            }
            SessionEvent::SubPos(v) => self.state.sub_pos = (*v).clamp(MIN_SUB_POS, MAX_SUB_POS),
            SessionEvent::SubTextChanged(v) => self.state.current_sub_text.clone_from(v),
            SessionEvent::Ended(v) => {
                self.state.ended = *v;
                if *v {
                    self.set_eof_paused(true);
                }
            }
            SessionEvent::AudioParameters { track, parameters } => {
                // Synchronous property reads can run ahead of queued aid events.
                if *track == self.state.audio {
                    self.state.audio_parameters.clone_from(parameters);
                }
            }
            SessionEvent::AudioBitrate(bitrate) => {
                self.state.audio_parameters.bitrate = *bitrate;
            }
            SessionEvent::Audio(v) => {
                if self.state.audio != *v {
                    self.reset_audio_track();
                    self.state.audio.clone_from(v);
                }
                if self.state.tracks.is_empty() {
                    if let MediaSourceState::Loaded { dirty, .. } = &mut self.source {
                        dirty.tracks = true;
                    }
                } else {
                    let selected_id = v.parse::<i64>().ok();
                    for t in &mut self.state.tracks {
                        if t.kind == TrackKind::Audio {
                            t.selected = selected_id == Some(t.id);
                        }
                    }
                }
            }
            SessionEvent::AudioDelay(v) => {
                if v.is_finite() {
                    self.state.audio_delay = v.clamp(-MAX_AUDIO_DELAY, MAX_AUDIO_DELAY);
                }
            }
            SessionEvent::Rotation(v) => self.state.rotation = *v,
            SessionEvent::SourceRotation(_) => {}
            SessionEvent::LoopFile(v) => self.state.loop_file = *v,
            SessionEvent::AbStart(v) => self.state.ab_start = *v,
            SessionEvent::AbEnd(v) => self.state.ab_end = *v,
            SessionEvent::Chapter(v) => {
                if !enh.has_timeline_owner {
                    // mpv uses -1 for "before the first chapter". Keep
                    // malformed lower values from leaking into navigation and
                    // snapshots as arbitrary negative chapter indexes.
                    self.state.current_chapter = (*v).max(-1);
                }
            }
            SessionEvent::ChaptersChanged => {
                if let MediaSourceState::Loaded { dirty, .. } = &mut self.source {
                    dirty.chapters = true;
                }
            }
            SessionEvent::TracksChanged => {
                if let MediaSourceState::Loaded { dirty, .. } = &mut self.source {
                    dirty.tracks = true;
                }
            }
            SessionEvent::Buffering(v) => self.state.buffering = *v,
            SessionEvent::CacheDuration(v) => {
                self.state.cache_duration = if v.is_finite() { v.max(0.) } else { 0. };
            }
            SessionEvent::Loaded => {
                let (loaded_ops, tracks) = self.promote_opening_to_loaded();
                ops.extend(loaded_ops);
                reattach = tracks;
            }
            SessionEvent::AudioDevices(_) => {}
            SessionEvent::Reconfigured => ops.push(MpvOp::SyncVideoParams),
            SessionEvent::Error(code) => {
                self.transition_to_failed(super::FailedEnhancements::default(), 0);
                ops.push(MpvOp::LogError(*code));
            }
        }
        (ops, reattach)
    }

    /// Consumes `dirty` flags in [`MediaSourceState::Loaded`] and emits refresh ops.
    pub fn take_deferred_refresh_ops(&mut self) -> Vec<MpvOp> {
        let MediaSourceState::Loaded { dirty, .. } = &mut self.source else {
            return Vec::new();
        };
        let mut ops = Vec::new();
        if dirty.tracks {
            dirty.tracks = false;
            ops.push(MpvOp::RefreshTracks);
        }
        if dirty.chapters {
            dirty.chapters = false;
            ops.push(MpvOp::RefreshChapters);
        }
        ops
    }
}

fn local_subtitle_ops(utf8_path: &str, restore_attachment_policy: bool) -> Vec<MpvOp> {
    let mut ops = vec![
        MpvOp::DisableHlsPolicy,
        MpvOp::cmd_sync(&["sub-add", utf8_path, "select"]),
    ];
    if restore_attachment_policy {
        ops.push(MpvOp::RestoreAttachmentPolicy);
    }
    ops
}

fn property_coalesce_slot(event: &SessionEvent) -> Option<u8> {
    match event {
        SessionEvent::Position(_) => Some(1),
        SessionEvent::Duration(_) => Some(2),
        SessionEvent::Volume(_) => Some(3),
        SessionEvent::Muted(_) => Some(4),
        SessionEvent::Speed(_) => Some(5),
        SessionEvent::Width(_) => Some(6),
        SessionEvent::Height(_) => Some(7),
        SessionEvent::Subtitles(_) => Some(8),
        SessionEvent::SubDelay(_) => Some(9),
        SessionEvent::Rotation(_) => Some(10),
        SessionEvent::SourceRotation(_) => Some(11),
        SessionEvent::LoopFile(_) => Some(12),
        SessionEvent::AbStart(_) => Some(13),
        SessionEvent::AbEnd(_) => Some(14),
        SessionEvent::Chapter(_) => Some(15),
        SessionEvent::AudioParameters { .. } => Some(16),
        SessionEvent::CacheDuration(_) => Some(17),
        SessionEvent::TracksChanged => Some(18),
        SessionEvent::ChaptersChanged => Some(19),
        SessionEvent::AudioDevices(_) => Some(20),
        SessionEvent::SecondarySubtitles(_) => Some(21),
        SessionEvent::SubPos(_) => Some(22),
        SessionEvent::AudioDelay(_) => Some(23),
        SessionEvent::Seekable(_) => Some(24),
        SessionEvent::SubTextChanged(_) => Some(25),
        SessionEvent::VideoCodec(_) => Some(26),
        SessionEvent::AudioBitrate(_) => Some(27),
        // Lifecycle barriers (`Loaded`, `Ended`, `Paused`, `Buffering`, `Seek`, `CommandReply`,
        // `Hardware`, `Audio`, `SubtitleTrack`, `Reconfigured`, `QueueOverflow`, `Error`)
        // preserve exact ordering and are never coalesced across.
        _ => None,
    }
}

/// Coalesces redundant property updates within a drained batch while preserving
/// exact ordering around lifecycle barrier events (`Loaded`, `Ended`, `Seek`,
/// `CommandReply`, `Paused`, `Error`, `QueueOverflow`).
pub fn coalesce_updates(mut batch: Vec<SessionUpdate>) -> Vec<SessionUpdate> {
    let len = batch.len();
    if len <= 1 {
        return batch;
    }
    // Mark surviving indices using a reverse pass per barrier-delimited segment:
    // keeping the last occurrence of each `(playlist_entry_id, slot)` preserves exact
    // order of last occurrence without shifting elements. Linear for a bounded
    // number of entry IDs per segment. The extra_seen scan is O(N * distinct IDs)
    // when a single segment spans many playlist entries.
    let mut stack_keep = [0u64; 16];
    let mut heap_keep: Vec<u64> = Vec::new();
    let keep_words: &mut [u64] = if len <= stack_keep.len() * 64 {
        &mut stack_keep
    } else {
        heap_keep.resize(len.div_ceil(64), 0);
        &mut heap_keep
    };
    let mut extra_seen: Vec<(Option<i64>, u32)> = Vec::new();
    let mut seg_start = 0usize;
    while seg_start < len {
        let mut seg_end = seg_start;
        while seg_end < len && property_coalesce_slot(&batch[seg_end].event).is_some() {
            seg_end += 1;
        }
        if seg_end > seg_start {
            let primary_id = batch[seg_end - 1].playlist_entry_id;
            let mut primary_mask = 0u32;
            extra_seen.clear();
            for i in (seg_start..seg_end).rev() {
                let slot = property_coalesce_slot(&batch[i].event).expect("coalescable");
                let bit = 1u32 << slot;
                let entry_id = batch[i].playlist_entry_id;
                let unseen = if entry_id == primary_id {
                    let fresh = (primary_mask & bit) == 0;
                    primary_mask |= bit;
                    fresh
                } else if let Some((_, mask)) =
                    extra_seen.iter_mut().find(|(id, _)| *id == entry_id)
                {
                    let fresh = (*mask & bit) == 0;
                    *mask |= bit;
                    fresh
                } else {
                    extra_seen.push((entry_id, bit));
                    true
                };
                if unseen {
                    keep_words[i >> 6] |= 1u64 << (i & 63);
                }
            }
        }
        if seg_end < len {
            keep_words[seg_end >> 6] |= 1u64 << (seg_end & 63);
            seg_start = seg_end + 1;
        } else {
            break;
        }
    }
    let mut idx = 0usize;
    batch.retain(|_| {
        let keep = (keep_words[idx >> 6] & (1u64 << (idx & 63))) != 0;
        idx += 1;
        keep
    });
    batch
}
