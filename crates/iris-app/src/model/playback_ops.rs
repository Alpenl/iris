//! Cross-controller playback coordination on [`super::AppModel`].
//!
//! Single-controller playback transport commands live directly on
//! [`crate::playback::PlaybackOrchestrator`] via [`AppModel::playback_mut`].

use std::time::Instant;

use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, DEFAULT_SUB_BACK_OPACITY,
    DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_POS, DEFAULT_SUB_SHADOW_OFFSET, DeinterlaceMode,
    MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_POS, MAX_SUB_SHADOW_OFFSET,
    MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SHADOW_OFFSET,
    ScreenshotFormat, sanitize_sub_font,
};

use super::AppModel;
use crate::playback::{PlaybackActionOutcome, PlaybackEventReport, SessionPort};
use crate::workbench::WorkbenchDomainChanges;

impl<S> AppModel<S> {
    pub fn set_screenshot_format(&mut self, format: ScreenshotFormat) -> WorkbenchDomainChanges {
        self.workbench.settings.screenshot_format = format;
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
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
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
        WorkbenchDomainChanges::changed()
    }
}

impl<S: SessionPort> AppModel<S> {
    pub fn step_sub_pos(&mut self, delta: i64) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let pos = self
            .workbench
            .settings
            .sub_pos
            .saturating_add(delta)
            .clamp(MIN_SUB_POS, MAX_SUB_POS);
        self.workbench.settings.sub_pos = pos;
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
        let out = self.playback.set_sub_pos(pos);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn reset_sub_pos(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.sub_pos = DEFAULT_SUB_POS;
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
        let out = self.playback.set_sub_pos(DEFAULT_SUB_POS);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn toggle_volume_boost(&mut self) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.volume_boost;
        self.workbench.settings.volume_boost = enabled;
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
        let out = self.playback.set_volume_boost(enabled);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn toggle_audio_pitch_correction(
        &mut self,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.audio_pitch_correction;
        self.workbench.settings.audio_pitch_correction = enabled;
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
        let out = self.playback.set_audio_pitch_correction(enabled);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn set_deinterlace(
        &mut self,
        mode: DeinterlaceMode,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.deinterlace = mode;
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
        let out = self.playback.set_deinterlace(mode);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn set_audio_channels(
        &mut self,
        mode: AudioChannelsMode,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.audio_channels = mode;
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
        let out = self.playback.set_audio_channels(mode);
        (out, WorkbenchDomainChanges::changed())
    }

    pub fn set_audio_eq_preset(
        &mut self,
        preset: AudioEqPreset,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench.settings.audio_eq_preset = preset;
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
        let out = self.playback.set_audio_eq_preset(preset);
        (out, WorkbenchDomainChanges::changed())
    }

    fn commit_sub_style(
        &mut self,
        osd: Option<String>,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        self.workbench
            .preset_rt
            .record_user_edit(&self.workbench.settings);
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
