//! Cross-controller playback coordination on [`super::AppModel`].
//!
//! Single-controller playback transport commands live directly on
//! [`crate::playback::PlaybackOrchestrator`] via [`AppModel::playback_mut`].

use std::path::Path;
use std::time::Instant;

use iris_core::catalog::QueueOrder;
use iris_core::ownership::{
    AutomationOutcome, AutomationOwner, ControlledStateKey, SessionOwnership,
};
use iris_core::player::Command;
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, DEFAULT_SUB_BACK_OPACITY,
    DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_POS, DEFAULT_SUB_SHADOW_OFFSET, DeinterlaceMode,
    MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_POS, MAX_SUB_SHADOW_OFFSET,
    MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SHADOW_OFFSET, OnEof,
    ScreenshotFormat, sanitize_sub_font,
};
use iris_core::store::FolderSkip;

use super::AppModel;
use crate::playback::{
    EofOutcome, EqChannel, PlaybackActionOutcome, PlaybackEventReport, SessionPort,
    SubtitleFlushOutcome,
};
use crate::workbench::WorkbenchDomainChanges;

impl<S> AppModel<S> {
    pub fn set_screenshot_format(&mut self, format: ScreenshotFormat) -> WorkbenchDomainChanges {
        self.workbench.settings.screenshot_format = format;
        self.workbench.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_screenshot_dir(&mut self, dir: &str) -> WorkbenchDomainChanges {
        let mut clean = String::new();
        for ch in dir.trim().chars().filter(|c| !c.is_control()) {
            if clean.len() + ch.len_utf8() > 1024 {
                break;
            }
            clean.push(ch);
        }
        self.workbench.settings.screenshot_dir = clean;
        self.workbench.save_settings();
        WorkbenchDomainChanges::changed()
    }
}

impl<S: SessionPort> AppModel<S> {
    /// Current video parent and its preferences. An absent inner value means the
    /// profile could not be read and must not be overwritten.
    pub fn current_folder_skip(&self) -> Option<(&Path, Option<FolderSkip>)> {
        if self.settings().privacy_mode || self.has_media_load_pending() {
            return None;
        }
        self.playback.current_folder_skip()
    }

    pub fn refresh_folder_skip(&mut self) -> bool {
        let Some((folder, _)) = self.current_folder_skip() else {
            return false;
        };
        let rule = self.catalog.store().folder_skip(folder).ok();
        self.playback.update_folder_skip(rule)
    }

    /// Reject stale settings controls after a media change or a sibling edit.
    pub fn set_folder_skip(
        &mut self,
        folder: &Path,
        expected: FolderSkip,
        next: FolderSkip,
    ) -> bool {
        if self.current_folder_skip() != Some((folder, Some(expected))) {
            return false;
        }
        if self
            .catalog
            .store()
            .save_folder_skip(folder, expected, next)
            .is_err()
        {
            self.refresh_folder_skip();
            return false;
        }
        self.playback.update_folder_skip(Some(next));
        true
    }

    pub fn step_sub_pos(&mut self, delta: i64) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let pos = self
            .workbench
            .settings
            .sub_pos
            .saturating_add(delta)
            .clamp(MIN_SUB_POS, MAX_SUB_POS);
        self.workbench.settings.sub_pos = pos;
        self.workbench.save_settings();
        let out = self.playback.set_sub_pos(pos);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn reset_sub_pos(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.sub_pos = DEFAULT_SUB_POS;
        self.workbench.save_settings();
        let out = self.playback.set_sub_pos(DEFAULT_SUB_POS);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn toggle_volume_boost(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.volume_boost;
        self.workbench.settings.volume_boost = enabled;
        self.workbench.save_settings();
        let out = self.playback.set_volume_boost(enabled);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn toggle_audio_pitch_correction(
        &mut self,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.audio_pitch_correction;
        self.workbench.settings.audio_pitch_correction = enabled;
        self.workbench.save_settings();
        let out = self.playback.set_audio_pitch_correction(enabled);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn set_deinterlace(
        &mut self,
        mode: DeinterlaceMode,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.deinterlace = mode;
        self.workbench.save_settings();
        let out = self.playback.set_deinterlace(mode);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn set_audio_channels(
        &mut self,
        mode: AudioChannelsMode,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.audio_channels = mode;
        self.workbench.save_settings();
        let out = self.playback.set_audio_channels(mode);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn set_audio_eq_preset(
        &mut self,
        preset: AudioEqPreset,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.audio_eq_preset = preset;
        self.workbench.save_settings();
        let out = self.playback.set_audio_eq_preset(preset);
        (out, WorkbenchDomainChanges::changed())
    }

    fn persist_video_eq_state(&mut self) {
        let state = self.playback.session().state();
        self.workbench.settings.video_eq_brightness = state.eq_brightness;
        self.workbench.settings.video_eq_contrast = state.eq_contrast;
        self.workbench.settings.video_eq_saturation = state.eq_saturation;
        self.workbench.settings.video_eq_gamma = state.eq_gamma;
        self.workbench.save_settings();
    }

    /// Applies a video EQ edit and persists the resulting four-channel tuple as
    /// the global playback default. A failed command leaves the previous setting
    /// untouched.
    pub fn set_video_eq(
        &mut self,
        channel: EqChannel,
        value: i64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let out = self.playback.set_video_eq(channel, value);
        if out.error.is_none() {
            self.persist_video_eq_state();
        }
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn step_video_eq(
        &mut self,
        channel: EqChannel,
        delta: i64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let out = self.playback.step_video_eq(channel, delta);
        if out.error.is_none() {
            self.persist_video_eq_state();
        }
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn apply_video_eq_profile(
        &mut self,
        profile: iris_core::settings::VideoEqProfile,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let out = self.playback.apply_video_eq_profile(profile);
        if out.error.is_none() {
            self.persist_video_eq_state();
        }
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn reset_video_eq(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let out = self.playback.reset_video_eq();
        if out.error.is_none() {
            self.persist_video_eq_state();
        }
        (out, WorkbenchDomainChanges::changed())
    }

    fn commit_sub_style(
        &mut self,
        osd: Option<String>,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.save_settings();
        let out = self.playback.apply_sub_style(&self.workbench.settings, osd);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn set_sub_font(&mut self, font: &str) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.sub_font = sanitize_sub_font(font);
        self.commit_sub_style(None)
    }

    pub fn step_sub_border_size(
        &mut self,
        delta: f64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (((self.workbench.settings.sub_border_size + delta) * 100.).round() / 100.)
            .clamp(MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE);
        self.workbench.settings.sub_border_size = next;
        self.commit_sub_style(None)
    }

    pub fn reset_sub_border_size(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.sub_border_size = DEFAULT_SUB_BORDER_SIZE;
        self.commit_sub_style(None)
    }

    pub fn step_sub_shadow_offset(
        &mut self,
        delta: f64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (((self.workbench.settings.sub_shadow_offset + delta) * 100.).round() / 100.)
            .clamp(MIN_SUB_SHADOW_OFFSET, MAX_SUB_SHADOW_OFFSET);
        self.workbench.settings.sub_shadow_offset = next;
        self.commit_sub_style(None)
    }

    pub fn reset_sub_shadow_offset(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.sub_shadow_offset = DEFAULT_SUB_SHADOW_OFFSET;
        self.commit_sub_style(None)
    }

    pub fn step_sub_back_opacity(
        &mut self,
        delta: i16,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (i16::from(self.workbench.settings.sub_back_opacity) + delta).clamp(
            i16::from(MIN_SUB_BACK_OPACITY),
            i16::from(MAX_SUB_BACK_OPACITY),
        ) as u8;
        self.workbench.settings.sub_back_opacity = next;
        self.commit_sub_style(None)
    }

    pub fn reset_sub_back_opacity(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.sub_back_opacity = DEFAULT_SUB_BACK_OPACITY;
        self.commit_sub_style(None)
    }

    pub fn set_sub_ass_override(
        &mut self,
        mode: AssOverride,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.sub_ass_override = mode;
        self.commit_sub_style(None)
    }

    pub fn reset_sub_style(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.sub_font.clear();
        self.workbench.settings.sub_border_size = DEFAULT_SUB_BORDER_SIZE;
        self.workbench.settings.sub_shadow_offset = DEFAULT_SUB_SHADOW_OFFSET;
        self.workbench.settings.sub_back_opacity = DEFAULT_SUB_BACK_OPACITY;
        self.workbench.settings.sub_ass_override = AssOverride::No;
        self.commit_sub_style(None)
    }
    pub fn seek_absolute(&mut self, seconds: f64) -> PlaybackActionOutcome {
        let out = self.playback.seek_absolute(seconds);
        if out.error.is_none() {
            self.plugins.notify_seek_advanced();
        }
        out
    }

    pub fn seek_relative_step(&mut self, forward: bool) -> PlaybackActionOutcome {
        let out = self
            .playback
            .seek_relative_step(self.workbench.settings.seek_step, forward);
        if out.error.is_none() {
            self.plugins.notify_seek_advanced();
        }
        out
    }

    pub fn seek_relative_large(&mut self, forward: bool) -> PlaybackActionOutcome {
        let out = self
            .playback
            .seek_relative_large(self.workbench.settings.seek_step, forward);
        if out.error.is_none() {
            self.plugins.notify_seek_advanced();
        }
        out
    }

    /// Returns this window's per-session playback automation ownership arbiter.
    pub fn playback_ownership(&self) -> &SessionOwnership {
        self.playback.ownership()
    }

    /// Routes a plugin automation command through per-session ownership arbitration,
    /// returning `(outcome, playback_outcome, optional_conflict_notice)`.
    pub fn apply_plugin_automation_command(
        &mut self,
        plugin_id: &str,
        rule_id: &str,
        command: Command,
    ) -> (
        AutomationOutcome,
        Option<PlaybackActionOutcome>,
        Option<String>,
    ) {
        let key = crate::playback::controlled_state_key_for_command(&command);
        let owner = AutomationOwner::new(plugin_id, rule_id);
        let (outcome, pb_out) = self.playback.request_automation_command(owner, command);
        let conflict_notice = match (&outcome, key) {
            (
                AutomationOutcome::ConflictPending {
                    active_owner,
                    challenger,
                },
                Some(state_key),
            ) => Some(crate::i18n::automation_conflict_notice(
                self.active_locale,
                state_key,
                active_owner,
                challenger,
            )),
            _ => None,
        };
        (outcome, pb_out, conflict_notice)
    }

    /// Resolves a pending automation ownership conflict in favor of `winner`.
    pub fn resolve_automation_conflict(
        &mut self,
        key: ControlledStateKey,
        request: u64,
        winner: AutomationOwner,
    ) -> anyhow::Result<()> {
        // Package commands carry the binding captured at dispatch. Headless
        // playback requests have no installed package to look up.
        if winner.installation.is_some() {
            self.reconcile_automation_owners();
        }
        self.playback
            .resolve_automation_conflict(key, request, winner)
    }

    /// Bumps the monotonic `content_revision` for subtitle `track_id` and immediately notifies
    /// `WindowSession` so any stale subtitle translation grants bound to older revisions are revoked.
    pub fn notify_subtitle_track_reloaded(&mut self, track_id: i64) -> u64 {
        let rev = self.playback.bump_subtitle_track_revision(track_id);
        self.plugins.set_subtitle_track_revision(track_id, rev);
        rev
    }

    /// Flushes deferred external subtitles onto playback and propagates bumped track revisions
    /// to `WindowSession`.
    pub fn flush_pending_subtitles(&mut self) -> SubtitleFlushOutcome {
        let out = self.playback.flush_pending_subtitles();
        self.sync_subtitle_track_revisions_to_plugins();
        out
    }

    pub(super) fn sync_subtitle_track_revisions_to_plugins(&mut self) {
        let tracks = self.playback.readable_subtitle_tracks();
        self.plugins.replace_subtitle_track_revisions(
            tracks
                .into_iter()
                .map(|item| (item.track.id, item.content_revision)),
        );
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

    /// Returns `true` when the active playback item belongs to (or is anchored by) `PlayQueue`.
    pub fn is_queue_active_for_current(&self) -> bool {
        let current_uri = self.playback.session().current_media_uri();
        self.catalog.is_queue_active(current_uri.as_ref())
    }

    /// Returns `true` when the user requested a one-shot stop after the current queued track.
    pub const fn queue_stop_after_current(&self) -> bool {
        self.queue_stop_after_current
    }

    /// Clears the one-shot queue stop-after-current marker (called on track open, stop, or queue clear).
    pub fn clear_queue_stop_after_current(&mut self) {
        self.queue_stop_after_current = false;
    }

    /// Computes the single authoritative active playback/loop mode across `PlayQueue`,
    /// plugin playlists, and local/remote folders:
    /// 1. Active single-track loop (`loop_file` or unloaded `OnEof::Loop`) always takes precedence.
    /// 2. When playing inside an active `PlayQueue`, respects one-shot `queue_stop_after_current`
    ///    and otherwise maps `PlayQueue::order()` (`Sequential -> Next`, `RepeatAll`, `Shuffle`),
    ///    preserving queue auto-advance even under default standalone `OnEof::Pause`.
    /// 3. Outside `PlayQueue`, uses `settings.on_eof` directly.
    pub fn effective_playback_mode(&self) -> OnEof {
        let session = self.playback.session();
        let st = session.state();
        if st.loop_file
            || (!session.is_loaded()
                && !st.is_live
                && self.workbench.settings.on_eof.is_loop_file())
        {
            return OnEof::Loop;
        }
        if self.is_queue_active_for_current() {
            if self.queue_stop_after_current {
                return OnEof::Pause;
            }
            return match self.catalog.queue_order() {
                QueueOrder::Sequential => OnEof::Next,
                QueueOrder::RepeatAll => OnEof::RepeatAll,
                QueueOrder::Shuffle => OnEof::Shuffle,
            };
        }
        if self.workbench.settings.on_eof.is_loop_file() {
            if st.is_live {
                return OnEof::Pause;
            }
            return if self.last_non_loop_on_eof.is_loop_file() {
                OnEof::Pause
            } else {
                self.last_non_loop_on_eof
            };
        }
        self.workbench.settings.on_eof
    }

    pub(super) fn clear_active_loop_for_queue(&mut self) -> WorkbenchDomainChanges {
        if self.workbench.settings.on_eof.is_loop_file() {
            let fallback = if self.last_non_loop_on_eof.is_loop_file() {
                OnEof::Pause
            } else {
                self.last_non_loop_on_eof
            };
            self.set_on_eof(fallback)
        } else if self.playback.session().state().loop_file {
            let _ = self.playback.session_mut().execute(Command::SetLoop(false));
            WorkbenchDomainChanges::empty()
        } else {
            WorkbenchDomainChanges::empty()
        }
    }

    /// Applies a unified 5-state playback/loop mode selection across both standalone/playlist
    /// contexts (`settings.on_eof`, persisted with `PresetRuntime` baseline isolation) and
    /// active `PlayQueue` contexts (`queue.order` + one-shot `queue_stop_after_current`).
    ///
    /// Returns `(workbench_changes, queue_changed)`.
    pub fn set_playback_mode(&mut self, mode: OnEof) -> (WorkbenchDomainChanges, bool) {
        let in_queue = self.is_queue_active_for_current();
        if in_queue {
            let mut queue_changed = false;
            self.queue_stop_after_current = mode == OnEof::Pause;
            let wb = if mode == OnEof::Loop {
                self.set_on_eof(OnEof::Loop)
            } else {
                // If persisted `on_eof` was `Loop`, restore the remembered non-loop setting so
                // the next queued track does not re-enable `loop-file=inf` on `Session::load`.
                let wb = self.clear_active_loop_for_queue();
                let target_order = match mode {
                    OnEof::Next => Some(QueueOrder::Sequential),
                    OnEof::RepeatAll => Some(QueueOrder::RepeatAll),
                    OnEof::Shuffle => Some(QueueOrder::Shuffle),
                    OnEof::Pause | OnEof::Loop => None,
                };
                if let Some(order) = target_order
                    && self.catalog.queue_order() != order
                {
                    self.catalog.set_queue_order(order);
                    let _ = self
                        .catalog
                        .save_queue_if_allowed(self.workbench.settings.privacy_mode);
                    queue_changed = true;
                }
                wb
            };
            return (wb, queue_changed);
        }

        self.queue_stop_after_current = false;
        if !mode.is_loop_file() {
            self.last_non_loop_on_eof = mode;
        }
        let wb = self.set_on_eof(mode);
        (wb, false)
    }

    /// Advances the unified playback/loop mode in canonical order:
    /// `Pause -> Next -> RepeatAll -> Loop -> Shuffle -> Pause`.
    pub fn cycle_playback_mode(&mut self) -> (OnEof, WorkbenchDomainChanges, bool) {
        let next = self.effective_playback_mode().next();
        let (wb, queue_changed) = self.set_playback_mode(next);
        (next, wb, queue_changed)
    }

    /// Toggles single-track loop (`OnEof::Loop`) while remembering the prior non-loop mode
    /// so pressing `L` twice restores `Next` / `RepeatAll` / `Shuffle` / `Pause` cleanly.
    pub fn toggle_single_loop(&mut self) -> (OnEof, WorkbenchDomainChanges, bool) {
        let cur = self.effective_playback_mode();
        let target = if cur.is_loop_file() {
            if self.is_queue_active_for_current() {
                match self.catalog.queue_order() {
                    QueueOrder::Sequential => OnEof::Next,
                    QueueOrder::RepeatAll => OnEof::RepeatAll,
                    QueueOrder::Shuffle => OnEof::Shuffle,
                }
            } else if self.last_non_loop_on_eof.is_loop_file() {
                OnEof::Pause
            } else {
                self.last_non_loop_on_eof
            }
        } else {
            if !self.is_queue_active_for_current() && !self.workbench.settings.on_eof.is_loop_file()
            {
                self.last_non_loop_on_eof = self.workbench.settings.on_eof;
            }
            OnEof::Loop
        };
        let (wb, queue_changed) = self.set_playback_mode(target);
        (target, wb, queue_changed)
    }

    pub fn process_session_updates(
        &mut self,
        batch: Vec<S::Update>,
        scrub_seeking: bool,
        now: Instant,
    ) -> PlaybackEventReport {
        let media_load_pending = self.has_media_load_pending();
        let effective_on_eof = self.effective_playback_mode();
        let report = self.playback.process_session_updates(
            batch,
            media_load_pending,
            self.plugins.scoped_released(),
            scrub_seeking,
            effective_on_eof,
            now,
        );
        if report.changes.seeked {
            self.plugins.notify_seek_advanced();
        }
        if report.changes.loaded_or_reconfigured || report.changes.subtitle_track_changed {
            self.sync_subtitle_track_revisions_to_plugins();
        }
        if let Some(wb) = self.custom_workbench.as_mut() {
            let st = self.playback.session().state();
            let media_gen = self.plugins.generation().media;
            wb.range.on_playback_tick(st.time_pos, media_gen, now);
        }
        if report.eof_outcome == EofOutcome::SaveAndSettle
            && report.eof_natural_settle
            && self.queue_stop_after_current
        {
            self.queue_stop_after_current = false;
        }
        report
    }

    /// Silently yields active, opening, or pending timed (`Video` / `Audio`) playback in this
    /// window to a sibling window that claimed playback (no OSD).
    pub fn yield_playback_to_sibling(&mut self) -> bool {
        self.playback.yield_playback(self.has_media_load_pending())
    }

    /// Returns `true` right after a media open commits iff this window opened timed (`Video` /
    /// `Audio`) media unpaused and was not yielded to a sibling while preparing.
    pub fn should_claim_playback_after_open(&self) -> bool {
        self.playback
            .should_claim_playback_after_open(self.has_media_load_pending())
    }

    /// Returns `true` when this window currently holds a non-yielded active, opening-unpaused,
    /// or unpausing timed playback claim (guards deferred cross-window claim tasks against races).
    pub fn holds_active_playback_claim(&self) -> bool {
        self.playback.holds_active_playback_claim()
    }
}
