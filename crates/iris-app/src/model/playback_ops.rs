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
use iris_core::photo::PhotoBackground;
use iris_core::player::{Command, PlaybackState, SeekStatus, TrackKind};
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, AudioPassthroughMode, DEFAULT_AUDIO_GAIN_DB,
    DEFAULT_AUDIO_MIX_DB, DEFAULT_SECONDARY_SUB_GAP, DEFAULT_SECONDARY_SUB_POS,
    DEFAULT_SUB_BACK_OPACITY, DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_POS, DEFAULT_SUB_SHADOW_OFFSET,
    DeinterlaceMode, MAX_AUDIO_GAIN_DB, MAX_AUDIO_MIX_DB, MAX_SECONDARY_SUB_GAP,
    MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_POS, MAX_SUB_SHADOW_OFFSET,
    MIN_AUDIO_GAIN_DB, MIN_AUDIO_MIX_DB, MIN_SECONDARY_SUB_GAP, MIN_SUB_BACK_OPACITY,
    MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SHADOW_OFFSET, OnEof, ScreenshotFormat, Settings,
    SlideshowInterval, SubLang, sanitize_sub_font,
};
use iris_core::store::FolderSkip;

use super::AppModel;
use crate::playback::{
    EofOutcome, EqChannel, MediaKeyInput, MediaKeyOutcome, PlaybackActionOutcome,
    PlaybackEventReport, PlaybackOrchestrator, SessionPort, SubtitleFlushOutcome,
};
use crate::workbench::{PersistMode, WorkbenchDomainChanges};

impl<S> AppModel<S> {
    pub fn set_screenshot_format(&mut self, format: ScreenshotFormat) -> WorkbenchDomainChanges {
        self.workbench.commit_field(
            |s| &mut s.screenshot_format,
            format,
            WorkbenchDomainChanges::changed(),
        )
    }

    pub fn set_screenshot_dir(
        &mut self,
        dir: &str,
    ) -> Result<WorkbenchDomainChanges, &'static str> {
        if !Settings::valid_screenshot_dir(dir) {
            return Err(self.active_locale.pick(
                "无法原样保存此路径，请选择其他目录",
                "This path cannot be saved exactly. Choose a different folder.",
            ));
        }
        // Do not publish a new destination or leave it queued for a later retry
        // unless the user's personal baseline can be saved.
        let mut settings = self.workbench.settings.clone();
        dir.clone_into(&mut settings.screenshot_dir);
        let mut runtime = self.workbench.preset_rt.clone();
        runtime.record_user_edit(&settings);
        if runtime.is_settings_write_blocked() || runtime.settings_save_pending() {
            if runtime.is_settings_write_blocked() {
                self.workbench.preset_rt.block_settings_writes();
            }
            return Err(self.active_locale.pick(
                "截图目录未更改，请检查设置文件",
                "Screenshot folder unchanged. Check settings.conf.",
            ));
        }
        self.workbench.settings = settings;
        self.workbench.preset_rt = runtime;
        Ok(WorkbenchDomainChanges::changed())
    }

    /// Returns `true` when deferred high-frequency global memory edits await a disk flush.
    pub fn has_deferred_memory_save(&self) -> bool {
        self.workbench.has_deferred_save()
    }

    /// Flushes any pending deferred global memory edits to `settings.conf`.
    pub fn flush_deferred_memory_save(&mut self) -> bool {
        self.workbench.flush_deferred_save()
    }

    /// Remembers the global "keep zoom and pan on photo page turns" preference.
    pub fn set_photo_keep_view(&mut self, keep_view: bool) -> WorkbenchDomainChanges {
        self.workbench
            .commit_settings_edit(PersistMode::Immediate, |s| s.photo_keep_view = keep_view)
    }

    /// Remembers the global photo slideshow interval (`3s` / `5s` / `10s`).
    pub fn set_slideshow_interval(
        &mut self,
        interval: SlideshowInterval,
    ) -> WorkbenchDomainChanges {
        self.workbench
            .commit_settings_edit(PersistMode::Immediate, |s| s.slideshow_interval = interval)
    }

    /// Remembers the global photo slideshow shuffle preference.
    pub fn set_slideshow_shuffle(&mut self, shuffle: bool) -> WorkbenchDomainChanges {
        self.workbench
            .commit_settings_edit(PersistMode::Immediate, |s| s.slideshow_shuffle = shuffle)
    }
}

impl<S: SessionPort> AppModel<S> {
    /// Demand across authorized, visible declarative views in this playback window.
    pub fn set_audio_analysis_mode(&mut self, mode: iris_core::player::AudioAnalysisMode) {
        use iris_api::ViewBinding;
        use iris_core::player::AudioAnalysisMode;
        let declared = self.active_custom_workbench().is_some_and(|wb| {
            let fields = &wb.bundle.derived_scope.bindings;
            match mode {
                AudioAnalysisMode::Off => false,
                AudioAnalysisMode::Levels => fields.contains(&ViewBinding::AudioLevels),
                AudioAnalysisMode::Spectrum => fields.contains(&ViewBinding::AudioSpectrum),
            }
        });
        let mode = if !declared || self.settings().privacy_mode || self.has_media_load_pending() {
            AudioAnalysisMode::Off
        } else {
            mode
        };
        self.playback.session_mut().set_audio_analysis_mode(mode);
    }

    pub fn audio_analysis_frame(&self) -> Option<iris_core::player::AudioAnalysisFrame> {
        self.playback.view().audio_analysis_frame()
    }

    /// Executes a user-initiated playback action and, on success, commits the resulting
    /// remembered fields into global [`Settings`] (respecting `PresetRuntime` ownership and
    /// immediate vs. debounced persistence).
    fn run_remembered_playback(
        &mut self,
        mode: PersistMode,
        action: impl FnOnce(&mut PlaybackOrchestrator<S>) -> PlaybackActionOutcome,
        remember: impl FnOnce(&PlaybackState, &mut Settings),
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let out = action(&mut self.playback);
        if out.error.is_some() {
            return (out, WorkbenchDomainChanges::empty());
        }
        let state = self.playback.session().state();
        let wb = self
            .workbench
            .commit_settings_edit(mode, |s| remember(state, s));
        (out, wb)
    }

    pub fn set_speed(&mut self, speed: f64) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.run_remembered_playback(
            PersistMode::Immediate,
            |pb| pb.set_speed(speed),
            |st, s| s.speed = Some(st.speed),
        )
    }

    pub fn step_speed(
        &mut self,
        direction: isize,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.run_remembered_playback(
            PersistMode::Immediate,
            |pb| pb.step_speed(direction),
            |st, s| s.speed = Some(st.speed),
        )
    }

    pub fn step_speed_fine(
        &mut self,
        direction: isize,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let step = self.workbench.settings.speed_step;
        self.run_remembered_playback(
            PersistMode::Deferred,
            |pb| pb.step_speed_fine(direction, step),
            |st, s| s.speed = Some(st.speed),
        )
    }

    pub fn step_speed_shortcut(
        &mut self,
        direction: isize,
        now: Instant,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let step = self.workbench.settings.speed_step;
        self.run_remembered_playback(
            PersistMode::Deferred,
            |pb| pb.step_speed_shortcut(direction, step, now),
            |st, s| s.speed = Some(st.speed),
        )
    }

    pub fn reset_speed(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.run_remembered_playback(
            PersistMode::Immediate,
            PlaybackOrchestrator::reset_speed,
            |st, s| s.speed = Some(st.speed),
        )
    }

    pub fn set_volume(
        &mut self,
        volume: f64,
        now: Instant,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.run_remembered_playback(
            PersistMode::Deferred,
            |pb| pb.set_volume(volume, now),
            |st, s| {
                s.volume = Some(st.volume);
                s.muted = st.muted;
            },
        )
    }

    pub fn adjust_volume_by(
        &mut self,
        delta: f64,
        now: Instant,
    ) -> Result<WorkbenchDomainChanges, anyhow::Error> {
        self.playback.adjust_volume_by(delta, now)?;
        let st = self.playback.session().state();
        let (volume, muted) = (st.volume, st.muted);
        Ok(self
            .workbench
            .commit_settings_edit(PersistMode::Deferred, |s| {
                s.volume = Some(volume);
                s.muted = muted;
            }))
    }

    pub fn reset_volume(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.run_remembered_playback(
            PersistMode::Immediate,
            PlaybackOrchestrator::reset_volume,
            |st, s| {
                s.volume = Some(st.volume);
                s.muted = st.muted;
            },
        )
    }

    pub fn toggle_mute(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.run_remembered_playback(
            PersistMode::Immediate,
            PlaybackOrchestrator::toggle_mute,
            |st, s| {
                s.volume = Some(st.volume);
                s.muted = st.muted;
            },
        )
    }

    pub fn toggle_subtitles(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.run_remembered_playback(
            PersistMode::Immediate,
            PlaybackOrchestrator::toggle_subtitles,
            |st, s| s.sub_visible = st.subs_visible,
        )
    }

    /// Clears the current media's primary subtitle slot without altering persisted
    /// global `settings.sub_visible` (symmetric with clearing the secondary slot).
    pub fn clear_primary_subtitle(&mut self) -> PlaybackActionOutcome {
        self.playback.clear_primary_subtitle()
    }

    fn sync_remembered_sub_lang_from_track(
        &mut self,
        lang: &str,
        title: &str,
    ) -> WorkbenchDomainChanges {
        let current = self.workbench.settings.sub_lang;
        let Some(inferred) = SubLang::from_track(lang, title, current) else {
            return WorkbenchDomainChanges::empty();
        };
        if inferred == current {
            return WorkbenchDomainChanges::empty();
        }
        let wb = self
            .workbench
            .commit_settings_edit(PersistMode::Immediate, |s| s.sub_lang = inferred);
        if wb.changed {
            self.playback.session_mut().set_sub_lang(inferred);
        }
        wb
    }

    pub fn select_subtitle(&mut self, id: i64) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let track_meta = self
            .playback
            .session()
            .tracks_of(TrackKind::Sub)
            .into_iter()
            .find(|tr| tr.id == id)
            .map(|tr| (tr.lang.clone(), tr.title.clone()));
        let out = self.playback.select_subtitle(id);
        if out.error.is_some() {
            return (out, WorkbenchDomainChanges::empty());
        }
        let subs_visible = self.playback.session().state().subs_visible;
        let prev_lang = self.workbench.settings.sub_lang;
        let inferred_lang = track_meta
            .as_ref()
            .and_then(|(lang, title)| SubLang::from_track(lang, title, prev_lang));
        let wb = self
            .workbench
            .commit_settings_edit(PersistMode::Immediate, |s| {
                s.sub_visible = subs_visible;
                if let Some(lang) = inferred_lang {
                    s.sub_lang = lang;
                }
            });
        if let Some(lang) = inferred_lang
            && lang != prev_lang
        {
            self.playback.session_mut().set_sub_lang(lang);
        }
        (out, wb)
    }

    pub fn cycle_subtitle_track(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.run_remembered_playback(
            PersistMode::Immediate,
            PlaybackOrchestrator::cycle_subtitle_track,
            |st, s| s.sub_visible = st.subs_visible,
        )
    }

    pub fn set_photo_background(
        &mut self,
        background: PhotoBackground,
    ) -> anyhow::Result<WorkbenchDomainChanges> {
        self.playback.set_photo_background(background)?;
        Ok(self
            .workbench
            .commit_settings_edit(PersistMode::Immediate, |s| {
                s.photo_background = background;
            }))
    }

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

    fn commit_playback_field<T: PartialEq>(
        &mut self,
        project: impl FnOnce(&mut Settings) -> &mut T,
        next: T,
        apply: impl FnOnce(&mut Self) -> PlaybackActionOutcome,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let wb = self
            .workbench
            .commit_field(project, next, WorkbenchDomainChanges::changed());
        (apply(self), wb)
    }

    fn set_primary_sub_pos(&mut self, pos: i64) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let pos = pos.clamp(MIN_SUB_POS, MAX_SUB_POS);
        self.commit_playback_field(
            |s| &mut s.sub_pos,
            pos,
            |this| {
                let mut out = this.playback.set_sub_pos(pos);
                if out.error.is_none() {
                    out.error = this.sync_stacked_secondary_sub_pos().error;
                }
                out
            },
        )
    }

    pub fn step_sub_pos(&mut self, delta: i64) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.set_primary_sub_pos(self.workbench.settings.sub_pos.saturating_add(delta))
    }

    pub fn reset_sub_pos(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.set_primary_sub_pos(DEFAULT_SUB_POS)
    }

    pub fn step_secondary_sub_pos(
        &mut self,
        delta: i64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let pos = self
            .workbench
            .settings
            .secondary_sub_pos
            .saturating_add(delta)
            .clamp(MIN_SUB_POS, MAX_SUB_POS);
        self.commit_playback_field(
            |s| &mut s.secondary_sub_pos,
            pos,
            |this| this.push_independent_secondary_sub_pos(pos),
        )
    }

    pub fn reset_secondary_sub_pos(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.secondary_sub_pos,
            DEFAULT_SECONDARY_SUB_POS,
            |this| this.push_independent_secondary_sub_pos(DEFAULT_SECONDARY_SUB_POS),
        )
    }

    /// Announces an independent secondary position step. While the secondary
    /// subtitle is stacked above the primary one the announcement is kept, but
    /// the stacked position stays in effect.
    fn push_independent_secondary_sub_pos(&mut self, pos: i64) -> PlaybackActionOutcome {
        if !self.workbench.settings.secondary_sub_follow_primary {
            return self
                .playback
                .set_secondary_sub_pos(pos, self.secondary_sub_titlebar_clearance);
        }
        let announced = pos.clamp(MIN_SUB_POS, MAX_SUB_POS);
        let prefix = self
            .playback
            .locale()
            .pick("副字幕位置", "Secondary Sub Position");
        self.playback.push_secondary_sub_pos(
            self.effective_secondary_sub_pos(),
            Some(format!("{prefix} · {announced}%")),
        )
    }

    /// Enables or disables stacking the secondary subtitle directly above the
    /// primary subtitle. Re-pushes the effective position and ASS vertical-position
    /// override so embedded ASS soft subtitles also stack and move together.
    pub fn set_secondary_sub_follow_primary(
        &mut self,
        follow: bool,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        if follow == self.workbench.settings.secondary_sub_follow_primary {
            return (
                PlaybackActionOutcome::default(),
                WorkbenchDomainChanges::empty(),
            );
        }
        let before_pos = self.effective_secondary_sub_pos();
        let before_ass = self.session_settings().sub_ass_override;
        self.workbench.settings.secondary_sub_follow_primary = follow;
        self.workbench.save_settings();
        let live = self.session_settings();
        let mut out = if live.secondary_sub_pos == before_pos {
            PlaybackActionOutcome::default()
        } else {
            self.playback
                .apply_secondary_sub_pos(live.secondary_sub_pos)
        };
        if live.sub_ass_override != before_ass {
            let style_out = self.playback.apply_sub_style(&live, None);
            if out.error.is_none() {
                out.error = style_out.error;
            }
        }
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn step_secondary_sub_gap(
        &mut self,
        delta: i64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let gap = self
            .workbench
            .settings
            .secondary_sub_gap
            .saturating_add(delta)
            .clamp(MIN_SECONDARY_SUB_GAP, MAX_SECONDARY_SUB_GAP);
        self.commit_playback_field(
            |s| &mut s.secondary_sub_gap,
            gap,
            |this| this.push_stacked_secondary_sub_gap(gap),
        )
    }

    pub fn reset_secondary_sub_gap(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.secondary_sub_gap,
            DEFAULT_SECONDARY_SUB_GAP,
            |this| this.push_stacked_secondary_sub_gap(DEFAULT_SECONDARY_SUB_GAP),
        )
    }

    /// Pushes the stacked secondary position after its gap changed; the gap has
    /// no effect (and no OSD) while the secondary subtitle uses its own position.
    fn push_stacked_secondary_sub_gap(&mut self, gap: i64) -> PlaybackActionOutcome {
        if !self.workbench.settings.secondary_sub_follow_primary {
            return PlaybackActionOutcome::default();
        }
        let prefix = self.playback.locale().pick("副字幕间距", "Secondary Gap");
        self.playback.push_secondary_sub_pos(
            self.effective_secondary_sub_pos(),
            Some(format!("{prefix} · {gap}%")),
        )
    }

    /// Re-pushes the stacked secondary position after the primary subtitle moved.
    fn sync_stacked_secondary_sub_pos(&mut self) -> PlaybackActionOutcome {
        if !self.workbench.settings.secondary_sub_follow_primary {
            return PlaybackActionOutcome::default();
        }
        self.playback
            .apply_secondary_sub_pos(self.effective_secondary_sub_pos())
    }

    pub fn secondary_subtitle_clearance(&self) -> i64 {
        self.secondary_sub_titlebar_clearance
    }

    /// Effective mpv `secondary-sub-pos` percent. When the secondary subtitle is
    /// stacked above the primary one it follows `sub_pos` minus the configured
    /// gap; otherwise it is the persisted position plus the transient
    /// overlay-titlebar clearance. Always clamped to the supported range.
    pub fn effective_secondary_sub_pos(&self) -> i64 {
        let settings = &self.workbench.settings;
        if settings.secondary_sub_follow_primary {
            (settings.sub_pos - settings.secondary_sub_gap).clamp(MIN_SUB_POS, MAX_SUB_POS)
        } else {
            (settings.secondary_sub_pos + self.secondary_sub_titlebar_clearance)
                .clamp(MIN_SUB_POS, MAX_SUB_POS)
        }
    }

    /// Records the transient overlay-titlebar clearance in percent points and pushes
    /// the effective secondary subtitle position to mpv without an OSD. A stacked
    /// secondary subtitle follows its primary anchor, so clearance does not move it.
    pub fn set_secondary_subtitle_clearance(&mut self, clearance: i64) -> PlaybackActionOutcome {
        let clearance = clearance.clamp(0, MAX_SUB_POS);
        if clearance == self.secondary_sub_titlebar_clearance {
            return PlaybackActionOutcome::default();
        }
        let before = self.effective_secondary_sub_pos();
        self.secondary_sub_titlebar_clearance = clearance;
        let after = self.effective_secondary_sub_pos();
        if after == before {
            return PlaybackActionOutcome::default();
        }
        self.playback.apply_secondary_sub_pos(after)
    }

    /// Settings snapshot for live mpv config: identical to the persisted workbench
    /// settings except `secondary_sub_pos` carries the effective position
    /// (stacked layout or transient titlebar clearance) and `sub_ass_override`
    /// upgrades `No -> Scale` while Follow Primary is enabled so embedded ASS
    /// soft subtitles honor `sub-pos` together with `secondary-sub-pos`.
    pub(super) fn session_settings(&self) -> Settings {
        let mut settings = self.workbench.settings.clone();
        settings.secondary_sub_pos = self.effective_secondary_sub_pos();
        if settings.secondary_sub_follow_primary && settings.sub_ass_override == AssOverride::No {
            settings.sub_ass_override = AssOverride::Scale;
        }
        settings
    }

    pub fn toggle_volume_boost(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.volume_boost;
        let out = self.playback.set_volume_boost(enabled);
        let max_vol = self.playback.session().state().max_volume;
        let clamped_vol = self.playback.session().state().volume;
        self.workbench.settings.volume_boost = enabled;
        if !enabled && self.workbench.settings.volume.is_some_and(|v| v > max_vol) {
            self.workbench.settings.volume = Some(clamped_vol);
        }
        self.workbench.save_settings();
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn toggle_audio_pitch_correction(
        &mut self,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.audio_pitch_correction;
        self.commit_playback_field(
            |s| &mut s.audio_pitch_correction,
            enabled,
            |this| this.playback.set_audio_pitch_correction(enabled),
        )
    }

    pub fn set_deinterlace(
        &mut self,
        mode: DeinterlaceMode,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.deinterlace,
            mode,
            |this| this.playback.set_deinterlace(mode),
        )
    }

    pub fn set_audio_channels(
        &mut self,
        mode: AudioChannelsMode,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.audio_channels,
            mode,
            |this| this.playback.set_audio_channels(mode),
        )
    }

    pub fn set_audio_passthrough(
        &mut self,
        mode: AudioPassthroughMode,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.audio_passthrough,
            mode,
            |this| this.playback.set_audio_passthrough(mode),
        )
    }

    pub fn toggle_audio_normalize_downmix(
        &mut self,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.audio_normalize_downmix;
        self.commit_playback_field(
            |s| &mut s.audio_normalize_downmix,
            enabled,
            |this| this.playback.set_audio_normalize_downmix(enabled),
        )
    }

    fn apply_audio_downmix_levels(
        &mut self,
        osd: Option<String>,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.save_settings();
        let out = self.playback.set_audio_downmix_levels(
            self.workbench.settings.audio_center_mix_db,
            self.workbench.settings.audio_surround_mix_db,
            self.workbench.settings.audio_lfe_downmix,
            osd,
        );
        (out, WorkbenchDomainChanges::changed())
    }

    fn format_db_osd(prefix: &str, db: f64) -> String {
        if db == 0.0 {
            format!("{prefix} · 0.0 dB")
        } else {
            format!("{prefix} · {db:+.1} dB")
        }
    }

    pub fn toggle_audio_lfe_downmix(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.audio_lfe_downmix;
        self.workbench.settings.audio_lfe_downmix = enabled;
        let osd = if enabled {
            self.active_locale
                .pick("低音 LFE 混入 · 开启", "Mix LFE Channel · On")
        } else {
            self.active_locale
                .pick("低音 LFE 混入 · 关闭", "Mix LFE Channel · Off")
        };
        self.apply_audio_downmix_levels(Some(osd.into()))
    }

    pub fn step_audio_center_mix_db(
        &mut self,
        delta: f64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (((self.workbench.settings.audio_center_mix_db + delta) * 10.0).round() / 10.0)
            .clamp(MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB);
        let next = if next.abs() < 0.05 { 0.0 } else { next };
        self.workbench.settings.audio_center_mix_db = next;
        let osd = Self::format_db_osd(self.active_locale.pick("中央声道", "Center Mix"), next);
        self.apply_audio_downmix_levels(Some(osd))
    }

    pub fn reset_audio_center_mix_db(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.audio_center_mix_db = DEFAULT_AUDIO_MIX_DB;
        let osd = Self::format_db_osd(
            self.active_locale.pick("中央声道", "Center Mix"),
            DEFAULT_AUDIO_MIX_DB,
        );
        self.apply_audio_downmix_levels(Some(osd))
    }

    pub fn step_audio_surround_mix_db(
        &mut self,
        delta: f64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (((self.workbench.settings.audio_surround_mix_db + delta) * 10.0).round()
            / 10.0)
            .clamp(MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB);
        let next = if next.abs() < 0.05 { 0.0 } else { next };
        self.workbench.settings.audio_surround_mix_db = next;
        let osd = Self::format_db_osd(self.active_locale.pick("环绕声道", "Surround Mix"), next);
        self.apply_audio_downmix_levels(Some(osd))
    }

    pub fn reset_audio_surround_mix_db(
        &mut self,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.audio_surround_mix_db = DEFAULT_AUDIO_MIX_DB;
        let osd = Self::format_db_osd(
            self.active_locale.pick("环绕声道", "Surround Mix"),
            DEFAULT_AUDIO_MIX_DB,
        );
        self.apply_audio_downmix_levels(Some(osd))
    }

    pub fn step_audio_gain_db(
        &mut self,
        delta: f64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (((self.workbench.settings.audio_gain_db + delta) * 10.0).round() / 10.0)
            .clamp(MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB);
        let next = if next.abs() < 0.05 { 0.0 } else { next };
        self.commit_playback_field(
            |s| &mut s.audio_gain_db,
            next,
            |this| this.playback.set_audio_gain_db(next),
        )
    }

    pub fn reset_audio_gain_db(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.audio_gain_db,
            DEFAULT_AUDIO_GAIN_DB,
            |this| this.playback.set_audio_gain_db(DEFAULT_AUDIO_GAIN_DB),
        )
    }

    /// Resets audio processing parameters (downmix normalization, LFE mix, center/surround
    /// mix levels, audio gain, and EQ preset) to neutral defaults while preserving the
    /// user's output speaker layout and passthrough topology.
    pub fn reset_audio_processing(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.audio_normalize_downmix = false;
        self.workbench.settings.audio_lfe_downmix = false;
        self.workbench.settings.audio_center_mix_db = DEFAULT_AUDIO_MIX_DB;
        self.workbench.settings.audio_surround_mix_db = DEFAULT_AUDIO_MIX_DB;
        self.workbench.settings.audio_gain_db = DEFAULT_AUDIO_GAIN_DB;
        self.workbench.settings.audio_eq_preset = AudioEqPreset::Flat;
        self.workbench.save_settings();
        let mut first_err = self.playback.set_audio_normalize_downmix(false).error;
        let swr = self.playback.set_audio_downmix_levels(
            DEFAULT_AUDIO_MIX_DB,
            DEFAULT_AUDIO_MIX_DB,
            false,
            None,
        );
        if first_err.is_none() {
            first_err = swr.error;
        }
        let gain = self.playback.set_audio_gain_db(DEFAULT_AUDIO_GAIN_DB);
        if first_err.is_none() {
            first_err = gain.error;
        }
        let eq = self.playback.set_audio_eq_preset(AudioEqPreset::Flat);
        if first_err.is_none() {
            first_err = eq.error;
        }
        let osd = first_err.is_none().then(|| {
            self.active_locale
                .pick("声音处理已重置", "Audio Processing Reset")
                .to_owned()
        });
        (
            PlaybackActionOutcome {
                osd,
                error: first_err,
                ..Default::default()
            },
            WorkbenchDomainChanges::changed(),
        )
    }

    pub fn set_audio_eq_preset(
        &mut self,
        preset: AudioEqPreset,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.audio_eq_preset,
            preset,
            |this| this.playback.set_audio_eq_preset(preset),
        )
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

    fn apply_live_sub_style(&mut self) -> PlaybackActionOutcome {
        let live = self.session_settings();
        self.playback.apply_sub_style(&live, None)
    }

    pub fn set_sub_font(&mut self, font: &str) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.sub_font,
            sanitize_sub_font(font),
            Self::apply_live_sub_style,
        )
    }

    pub fn step_sub_border_size(
        &mut self,
        delta: f64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (((self.workbench.settings.sub_border_size + delta) * 100.).round() / 100.)
            .clamp(MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE);
        self.commit_playback_field(|s| &mut s.sub_border_size, next, Self::apply_live_sub_style)
    }

    pub fn reset_sub_border_size(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.sub_border_size,
            DEFAULT_SUB_BORDER_SIZE,
            Self::apply_live_sub_style,
        )
    }

    pub fn step_sub_shadow_offset(
        &mut self,
        delta: f64,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (((self.workbench.settings.sub_shadow_offset + delta) * 100.).round() / 100.)
            .clamp(MIN_SUB_SHADOW_OFFSET, MAX_SUB_SHADOW_OFFSET);
        self.commit_playback_field(
            |s| &mut s.sub_shadow_offset,
            next,
            Self::apply_live_sub_style,
        )
    }

    pub fn reset_sub_shadow_offset(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.sub_shadow_offset,
            DEFAULT_SUB_SHADOW_OFFSET,
            Self::apply_live_sub_style,
        )
    }

    pub fn step_sub_back_opacity(
        &mut self,
        delta: i16,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let next = (i16::from(self.workbench.settings.sub_back_opacity) + delta).clamp(
            i16::from(MIN_SUB_BACK_OPACITY),
            i16::from(MAX_SUB_BACK_OPACITY),
        ) as u8;
        self.commit_playback_field(
            |s| &mut s.sub_back_opacity,
            next,
            Self::apply_live_sub_style,
        )
    }

    pub fn reset_sub_back_opacity(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.sub_back_opacity,
            DEFAULT_SUB_BACK_OPACITY,
            Self::apply_live_sub_style,
        )
    }

    pub fn set_sub_ass_override(
        &mut self,
        mode: AssOverride,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.commit_playback_field(
            |s| &mut s.sub_ass_override,
            mode,
            Self::apply_live_sub_style,
        )
    }

    pub fn reset_sub_style(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let wb = self
            .workbench
            .commit_settings_edit(PersistMode::Immediate, |s| {
                s.sub_font.clear();
                s.sub_border_size = DEFAULT_SUB_BORDER_SIZE;
                s.sub_shadow_offset = DEFAULT_SUB_SHADOW_OFFSET;
                s.sub_back_opacity = DEFAULT_SUB_BACK_OPACITY;
                s.sub_ass_override = AssOverride::No;
            });
        (self.apply_live_sub_style(), wb)
    }

    fn seek_dispatched(&mut self) {
        if self.plugins.notify_seek_advanced() {
            self.playback.cancel_in_flight_load(true);
        }
    }

    fn finish_seek(&mut self, out: PlaybackActionOutcome) -> PlaybackActionOutcome {
        if out.repositioned {
            self.seek_dispatched();
        }
        out
    }

    pub fn seek_percent(&mut self, pct: f64, exact: bool) -> anyhow::Result<()> {
        if self.playback.seek_percent(pct, exact)? {
            self.seek_dispatched();
        }
        Ok(())
    }

    pub fn handle_media_key(&mut self, key: MediaKeyInput) -> MediaKeyOutcome {
        let outcome = self.playback.handle_media_key(key);
        if matches!(key, MediaKeyInput::Seek(_))
            && matches!(outcome, MediaKeyOutcome::Executed { .. })
        {
            self.seek_dispatched();
        }
        outcome
    }

    pub fn replay_current(&mut self) -> PlaybackActionOutcome {
        let out = self.playback.replay_current();
        self.finish_seek(out)
    }

    pub fn frame_step(&mut self, forward: bool) -> PlaybackActionOutcome {
        let out = self.playback.frame_step(forward);
        self.finish_seek(out)
    }

    pub fn seek_subtitle_cue(&mut self, next: bool) -> PlaybackActionOutcome {
        let out = self.playback.seek_subtitle_cue(next);
        self.finish_seek(out)
    }

    pub fn step_chapter(&mut self, next: bool) -> PlaybackActionOutcome {
        let out = self.playback.step_chapter(next);
        self.finish_seek(out)
    }

    pub fn select_chapter(&mut self, index: usize) -> PlaybackActionOutcome {
        let out = self.playback.select_chapter(index);
        self.finish_seek(out)
    }

    pub fn seek_absolute(&mut self, seconds: f64) -> PlaybackActionOutcome {
        let out = self.playback.seek_absolute(seconds);
        self.finish_seek(out)
    }

    pub fn seek_relative_step(&mut self, forward: bool) -> PlaybackActionOutcome {
        let out = self
            .playback
            .seek_relative_step(self.workbench.settings.seek_step, forward);
        self.finish_seek(out)
    }

    pub fn seek_relative_large(&mut self, forward: bool) -> PlaybackActionOutcome {
        let out = self
            .playback
            .seek_relative_large(self.workbench.settings.seek_step, forward);
        self.finish_seek(out)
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

    /// Flushes deferred external subtitles onto playback, propagates bumped track revisions
    /// to `WindowSession`, and remembers `sub_visible = true` when a Primary track loaded.
    pub fn flush_pending_subtitles(&mut self) -> (SubtitleFlushOutcome, WorkbenchDomainChanges) {
        let (out, loaded_primary) = self.playback.flush_pending_subtitles_detailed();
        self.sync_subtitle_track_revisions_to_plugins();
        let wb = if loaded_primary {
            self.workbench
                .commit_settings_edit(PersistMode::Immediate, |s| s.sub_visible = true)
        } else {
            WorkbenchDomainChanges::empty()
        };
        (out, wb)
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
        let settings = self.session_settings();
        self.playback
            .recover_after_gpu_reset(reset_gen, restored_vid, &settings, zoom, pan)
    }

    /// Returns `true` when the active playback item belongs to (or is anchored by) `PlayQueue`.
    pub fn is_queue_active_for_current(&self) -> bool {
        let current_uri = self.playback.session().current_media_uri();
        self.catalog.is_queue_active(current_uri.as_ref())
    }

    /// Computes the single authoritative active playback/loop mode across `PlayQueue`,
    /// plugin playlists, and local/remote folders:
    /// 1. Active single-track loop (`loop_file` or unloaded `OnEof::Loop`) always takes precedence.
    /// 2. When playing inside an active `PlayQueue`, respects `queue_pause_after_each`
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
            return self.queue_non_loop_mode();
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

    fn queue_non_loop_mode(&self) -> OnEof {
        if self.queue_pause_after_each {
            return OnEof::Pause;
        }
        match self.catalog.queue_order() {
            QueueOrder::Sequential => OnEof::Next,
            QueueOrder::RepeatAll => OnEof::RepeatAll,
            QueueOrder::Shuffle => OnEof::Shuffle,
        }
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
    /// active `PlayQueue` contexts (`queue.order` + `queue_pause_after_each`).
    ///
    /// Returns `(workbench_changes, queue_changed)`.
    pub fn set_playback_mode(&mut self, mode: OnEof) -> (WorkbenchDomainChanges, bool) {
        let in_queue = self.is_queue_active_for_current();
        if in_queue {
            let mut queue_changed = false;
            if mode != OnEof::Loop && self.queue_pause_after_each != (mode == OnEof::Pause) {
                self.catalog.invalidate_playlist_rows();
                self.queue_pause_after_each = mode == OnEof::Pause;
            }
            let wb = if mode == OnEof::Loop {
                self.set_on_eof(OnEof::Loop)
            } else {
                // If persisted `on_eof` was `Loop`, restore the remembered non-loop setting so
                // the next queued track does not re-enable `loop-file=inf` on `Session::load`.
                let wb = if self.catalog.queue_return_anchor().is_some() && mode != OnEof::Pause {
                    self.set_on_eof(mode)
                } else {
                    self.clear_active_loop_for_queue()
                };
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

        self.queue_pause_after_each = false;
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
                self.queue_non_loop_mode()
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
        let before = self.playback.session().state();
        let step = before.seek_status;
        let previous_position = before.time_pos;
        let mut report = self.playback.process_session_updates(
            batch,
            media_load_pending,
            self.plugins.scoped_released(),
            scrub_seeking,
            effective_on_eof,
            now,
        );
        // Repeated paused observations are still the cleared sample. A new
        // seek can intentionally land on that same timestamp.
        let moved = report
            .position
            .is_some_and(|t| t.is_finite() && t != previous_position);
        let advanced_frame = step.advancing_frame() && moved;
        if report.became_actively_playing
            || report.changes.seek_settled
            || report.eof_outcome != EofOutcome::None
            || advanced_frame
            || (moved
                && (report.advanced_while_playing || step.is_step())
                && self.playback.session().state().seek_status == SeekStatus::Settled)
        {
            self.catalog.playback_advanced();
        }
        if step.is_step() {
            if report.changes.seeked || advanced_frame {
                self.seek_dispatched();
            } else if !self.playback.session().state().seek_status.is_step() {
                self.plugins.resume_variant_after_step();
            }
        }
        if let Some(item) = self
            .plugins
            .confirm_new_stream_item(self.playback.session_mut(), &mut report)
        {
            self.confirm_opened_item(item);
        } else if report.error_code.is_some() {
            self.opening_native_queue = None;
        } else if report.changes.loaded
            && self.playback.session().is_loaded()
            && let Some((generation, uri, replay)) = self.opening_native_queue.take()
            && generation == self.playback.committed_generation()
            && self.playback.session().current_media_uri().as_ref() == Some(&uri)
        {
            self.confirm_opened_item(crate::plugins::ConfirmedStreamItem::Queue {
                uri,
                replay,
                entry: None,
            });
        }
        if report.changes.loaded_or_reconfigured || report.changes.subtitle_track_changed {
            self.sync_subtitle_track_revisions_to_plugins();
        }
        if let Some((lang, title)) = report.cycled_subtitle_track.clone() {
            let wb = self.sync_remembered_sub_lang_from_track(&lang, &title);
            report.workbench_synced |= wb.changed;
        }
        if let Some(wb) = self.custom_workbench.as_mut() {
            let st = self.playback.session().state();
            let media_gen = self.plugins.generation().media;
            wb.range.on_playback_tick(st.time_pos, media_gen, now);
        }
        report
    }

    /// Silently yields active, opening, or pending timed (`Video` / `Audio`) playback in this
    /// window to a sibling window that claimed playback (no OSD).
    pub fn yield_playback_to_sibling(&mut self) -> bool {
        // Resolving a variant keeps current controls enabled, but the incoming
        // stream still inherits a sibling's claim on this generation.
        self.playback
            .yield_playback(self.has_media_load_pending() || self.plugins.has_pending_resolve())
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
