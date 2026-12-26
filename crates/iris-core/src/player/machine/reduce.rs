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
use super::super::model::{
    ScreenshotCompletion, SeekStatus, SessionEvent, SessionUpdate, SubtitleSlot, TrackKind,
};
use super::super::mpv_path;
use super::{
    EnhancementView, LoadedTransport, MediaSourceState, MpvOp, PendingExternalSubtitle,
    PlayerMachine,
};

pub(in crate::player) type ReduceOutcome = (Vec<MpvOp>, Vec<Arc<dyn ExternalTrack>>);

impl PlayerMachine {
    /// Validates a resolved local subtitle path as UTF-8 and either emits immediate
    /// `sub-add` ops or queues it in `Loaded::deferred_local_subs` while async track
    /// additions remain in flight.
    pub fn queue_or_emit_local_subtitle(
        &mut self,
        resolved: &Path,
        slot: SubtitleSlot,
        has_pending_plugin_adds: bool,
        has_any_plugin_tracks: bool,
    ) -> Result<Vec<MpvOp>> {
        let utf8_path = mpv_path(resolved)?.to_owned();
        ensure!(
            matches!(&self.source, MediaSourceState::Loaded { identity, .. }
                if matches!(identity.kind, Kind::Video | Kind::Audio)),
            "subtitle attachment requires loaded video or audio media"
        );
        self.supersede_subtitle_selection(slot);
        if let MediaSourceState::Loaded {
            deferred_local_subs,
            ..
        } = &mut self.source
        {
            // A retargeted file must not be assigned to its old slot if the
            // track list refreshes before a plugin finishes attaching tracks.
            for pending in &mut self.pending_external_subtitles {
                if same_external_subtitle_path(&pending.utf8_path, &utf8_path) {
                    pending.slot = None;
                }
            }
            deferred_local_subs.retain(|p| !same_external_subtitle_path(&p.utf8_path, &utf8_path));
            deferred_local_subs.push(PendingExternalSubtitle {
                utf8_path,
                slot: Some(slot),
                show_on_select: true,
            });
        }
        Ok(self.drain_deferred_local_subs(has_pending_plugin_adds, has_any_plugin_tracks))
    }

    fn pending_subtitle_selection_mut(
        &mut self,
        slot: SubtitleSlot,
    ) -> Option<&mut PendingExternalSubtitle> {
        let MediaSourceState::Loaded {
            deferred_local_subs,
            ..
        } = &mut self.source
        else {
            return None;
        };
        self.pending_external_subtitles
            .iter_mut()
            .chain(deferred_local_subs)
            .find(|pending| pending.slot == Some(slot))
    }

    fn supersede_subtitle_selection(&mut self, slot: SubtitleSlot) {
        if let Some(pending) = self.pending_subtitle_selection_mut(slot) {
            pending.slot = None;
        }
    }

    fn supersede_subtitle_visibility(&mut self, slot: SubtitleSlot) {
        if let Some(pending) = self.pending_subtitle_selection_mut(slot) {
            pending.show_on_select = false;
        }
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
        let deferred = std::mem::take(deferred_local_subs);
        dirty.tracks = true;
        deferred
            .into_iter()
            .flat_map(|pending| self.attach_local_subtitle_ops(pending, restore_policy))
            .collect()
    }

    fn attach_local_subtitle_ops(
        &mut self,
        request: PendingExternalSubtitle,
        restore_policy: bool,
    ) -> Vec<MpvOp> {
        let mut ops = Vec::new();
        let primary = request.slot == Some(SubtitleSlot::Primary);
        if let Some(pending) = self
            .pending_external_subtitles
            .iter_mut()
            .find(|pending| same_external_subtitle_path(&pending.utf8_path, &request.utf8_path))
        {
            pending.slot = request.slot;
            pending.show_on_select = request.show_on_select;
        } else if let Some(id) = self.existing_external_subtitle_id(&request.utf8_path) {
            return request.slot.map_or_else(Vec::new, |slot| {
                self.assign_subtitle_to_slot(slot, id, request.show_on_select)
            });
        } else {
            ops.push(MpvOp::DisableHlsPolicy);
            // After FILE_LOADED, auto registers an external track without taking sid.
            ops.push(MpvOp::AddLocalSubtitle {
                path: request.utf8_path.clone(),
                mode: if primary { "select" } else { "auto" },
            });
            if restore_policy {
                ops.push(MpvOp::RestoreAttachmentPolicy);
            }
            self.pending_external_subtitles.push(request);
        }
        // A failed sub-add must not reveal the previously selected track.
        // Apply visibility together with the slot once its track id is known.
        ops
    }

    pub(in crate::player) fn rollback_pending_external_subtitle(&mut self, utf8_path: &str) {
        self.pending_external_subtitles
            .retain(|p| !same_external_subtitle_path(&p.utf8_path, utf8_path));
    }

    fn existing_external_subtitle_id(&self, utf8_path: &str) -> Option<i64> {
        self.state
            .tracks
            .iter()
            .find(|track| {
                track.kind == TrackKind::Sub
                    && track.external
                    && track
                        .external_path
                        .as_deref()
                        .is_some_and(|path| same_external_subtitle_path(path, utf8_path))
            })
            .map(|track| track.id)
    }

    /// Matches pending external subtitle paths in the refreshed track list and
    /// assigns every resolved track to its requested slot. Entries whose track
    /// has not appeared yet stay pending for the next refresh.
    pub(in crate::player) fn resolve_pending_external_subtitles(&mut self) -> Vec<MpvOp> {
        if self.pending_external_subtitles.is_empty() {
            return Vec::new();
        }
        let pending = std::mem::take(&mut self.pending_external_subtitles);
        let mut unresolved = Vec::new();
        let mut ops = Vec::new();
        for entry in pending {
            let Some(slot) = entry.slot else { continue };
            match self.existing_external_subtitle_id(&entry.utf8_path) {
                Some(id) => {
                    ops.extend(self.assign_subtitle_to_slot(slot, id, entry.show_on_select))
                }
                None => unresolved.push(entry),
            }
        }
        self.pending_external_subtitles = unresolved;
        ops
    }

    /// Places track `id` into `slot`, swapping with the other slot when the track
    /// already occupies it. Clearing the vacated slot keeps both slots exclusive.
    pub(in crate::player) fn assign_subtitle_to_slot(
        &mut self,
        slot: SubtitleSlot,
        id: i64,
        show_on_select: bool,
    ) -> Vec<MpvOp> {
        let id_str = id.to_string();
        let other_id = match slot {
            SubtitleSlot::Primary => self.state.secondary_sub.parse::<i64>().ok(),
            SubtitleSlot::Secondary => self.selected_primary_subtitle_id(),
        };
        let old_slot_id = match slot {
            SubtitleSlot::Primary => self.selected_primary_subtitle_id(),
            SubtitleSlot::Secondary => self.state.secondary_sub.parse::<i64>().ok(),
        };
        let swap = other_id == Some(id);
        let mut ops = Vec::new();
        match slot {
            SubtitleSlot::Primary => {
                self.set_primary_subtitle_selected(id);
                ops.push(MpvOp::cmd_async(&["set", "sid", &id_str]));
                if show_on_select {
                    self.state.subs_visible = true;
                    ops.push(self.sub_visibility_op());
                }
                if swap {
                    match old_slot_id.filter(|old| *old != id) {
                        Some(old) => {
                            let old_str = old.to_string();
                            self.state.secondary_sub.clone_from(&old_str);
                            ops.push(MpvOp::cmd_async(&["set", "secondary-sid", &old_str]));
                            if show_on_select {
                                self.state.secondary_subs_visible = true;
                                ops.push(self.secondary_sub_visibility_op());
                            }
                        }
                        None => {
                            self.state.secondary_sub.clear();
                            ops.push(MpvOp::cmd_async(&["set", "secondary-sid", "no"]));
                        }
                    }
                }
            }
            SubtitleSlot::Secondary => {
                self.state.secondary_sub.clone_from(&id_str);
                ops.push(MpvOp::cmd_async(&["set", "secondary-sid", &id_str]));
                if show_on_select {
                    self.state.secondary_subs_visible = true;
                    ops.push(self.secondary_sub_visibility_op());
                }
                if swap {
                    match old_slot_id.filter(|old| *old != id) {
                        Some(old) => {
                            self.set_primary_subtitle_selected(old);
                            let old_str = old.to_string();
                            ops.push(MpvOp::cmd_async(&["set", "sid", &old_str]));
                            if show_on_select {
                                self.state.subs_visible = true;
                                ops.push(self.sub_visibility_op());
                            }
                        }
                        None => {
                            self.clear_primary_subtitle_selected();
                            ops.push(MpvOp::cmd_async(&["set", "sid", "no"]));
                        }
                    }
                }
            }
        }
        ops
    }

    pub(super) fn selected_primary_subtitle_id(&self) -> Option<i64> {
        self.state
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Sub && track.selected)
            .map(|track| track.id)
    }

    fn set_primary_subtitle_selected(&mut self, id: i64) {
        for track in &mut self.state.tracks {
            if track.kind == TrackKind::Sub {
                track.selected = track.id == id;
            }
        }
    }

    pub(super) fn clear_primary_subtitle_selected(&mut self) {
        for track in &mut self.state.tracks {
            if track.kind == TrackKind::Sub {
                track.selected = false;
            }
        }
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
                    | SessionEvent::SecondarySubPos(_)
                    | SessionEvent::Subtitles(_)
                    | SessionEvent::SecondarySubtitles(_)
            )
        {
            return None;
        }
        let opening_photo = self.opening_local_photo();
        match &update.event {
            // An overflow resync may already have promoted this entry. A late
            // FILE_LOADED must not restore filters or publish a second load.
            SessionEvent::Loaded if !matches!(self.source, MediaSourceState::Opening { .. }) => {
                None
            }
            SessionEvent::Loaded | SessionEvent::Reconfigured if opening_photo => None,
            SessionEvent::CommandReply { id, .. }
                if matches!(&self.source, MediaSourceState::Opening {
                    photo_restart_barrier: Some(barrier), ..
                } if id == barrier) =>
            {
                // No restart from this entry survived before the recovery barrier.
                // Surface a recoverable failure instead of guessing from dimensions.
                Some(&SessionEvent::Error(-1))
            }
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

    fn presentation_position(&mut self, observed: f64) -> f64 {
        // mpv computes audio PTS as written PTS minus speed * output delay.
        // Even with pause=yes, changing speed can move that estimate across a
        // cue boundary. Once the seek lands, only a transport change can
        // advance the paused clock. Video always follows its displayed frame.
        if self.state.seek_status == SeekStatus::Settled
            && let Some(target) = self.state.paused_seek_target
        {
            if self.state.paused
                && self.kind() == Some(Kind::Audio)
                && self.is_loaded()
                && !self.state.is_live
                && target < self.state.duration
                && observed.is_finite()
            {
                return target;
            }
            self.state.paused_seek_target = None;
        }
        if observed.is_finite() {
            observed.max(0.)
        } else {
            0.
        }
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
                self.state.time_pos = self.presentation_position(*v);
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
            SessionEvent::Width(v) | SessionEvent::Height(v) => {
                // A dimension notification only invalidates the cached pair.
                // The first frame of a local photo triggers its own full sync.
                if *v > 0 && !self.opening_local_photo() {
                    ops.push(MpvOp::SyncVideoSize);
                }
            }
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
            SessionEvent::SecondarySubtitles(v) if !self.subs_withheld => {
                self.state.secondary_subs_visible = *v;
            }
            SessionEvent::SecondarySubtitles(_) => {}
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
            SessionEvent::SecondarySubPos(v) => {
                self.state.secondary_sub_pos = (*v).clamp(MIN_SUB_POS, MAX_SUB_POS);
            }
            SessionEvent::SubTextChanged(v) => self.state.current_sub_text.clone_from(v),
            SessionEvent::SecondarySubTextChanged(v) => {
                self.state.secondary_sub_text.clone_from(v);
            }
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
            SessionEvent::CacheEnd(v) => {
                self.state.cache_end = v.filter(|t| t.is_finite() && *t > 0.);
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
        if dirty.tags {
            dirty.tags = false;
            ops.push(MpvOp::RefreshTags);
        }
        ops
    }
}

fn same_external_subtitle_path(track_path: &str, requested: &str) -> bool {
    // A backslash in a Unix filename is a literal character.
    track_path == requested
        || (cfg!(windows)
            && track_path
                .replace('\\', "/")
                .eq_ignore_ascii_case(&requested.replace('\\', "/")))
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
        SessionEvent::CacheEnd(_) => Some(17),
        SessionEvent::TracksChanged => Some(18),
        SessionEvent::ChaptersChanged => Some(19),
        SessionEvent::AudioDevices(_) => Some(20),
        SessionEvent::SecondarySubtitles(_) => Some(21),
        SessionEvent::SubPos(_) => Some(22),
        SessionEvent::SecondarySubPos(_) => Some(29),
        SessionEvent::AudioDelay(_) => Some(23),
        SessionEvent::Seekable(_) => Some(24),
        SessionEvent::SubTextChanged(_) => Some(25),
        SessionEvent::SecondarySubTextChanged(_) => Some(30),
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
