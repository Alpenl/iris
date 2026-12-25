//! Pure command reducers on [`PlayerMachine`], emitting declarative [`MpvOp`]s
//! without calling `libmpv` directly.

use std::path::Path;

use anyhow::Result;

use crate::library::Kind;
use crate::player::machine::{
    MAX_PENDING_SCREENSHOTS, MediaSourceState, MpvOp, PendingScreenshot, PlayerMachine,
};
use crate::player::model::{
    AspectMode, Command, PlayerActionError, SubtitleSlot, sanitize_audio_device, ui_volume_to_mpv,
};
use crate::player::mpv_path;
use crate::settings::{
    AssOverride, BOOST_MAX_VOLUME, DEFAULT_AUDIO_GAIN_DB, DEFAULT_AUDIO_MIX_DB, DEFAULT_MAX_VOLUME,
    DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_SHADOW_OFFSET, MAX_AUDIO_DELAY, MAX_AUDIO_GAIN_DB,
    MAX_AUDIO_MIX_DB, MAX_SPEED, MAX_SUB_BORDER_SIZE, MAX_SUB_DELAY, MAX_SUB_POS,
    MAX_SUB_SHADOW_OFFSET, MAX_VIDEO_EQ, MIN_AUDIO_GAIN_DB, MIN_AUDIO_MIX_DB, MIN_SPEED,
    MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SHADOW_OFFSET, audio_swresample_opts,
    sanitize_sub_font, sub_back_color_hex,
};

fn apply_delay(slot: &mut f64, prop: &str, value: f64, max_abs: f64) -> Vec<MpvOp> {
    let next = ((value * 100.).round() / 100.).clamp(-max_abs, max_abs);
    *slot = next;
    vec![MpvOp::SetPropertyF64Async {
        name: prop.into(),
        value: next,
    }]
}

fn apply_sub_delay(slot: &mut f64, value: f64, max_abs: f64) -> Vec<MpvOp> {
    let next = ((value * 100.).round() / 100.).clamp(-max_abs, max_abs);
    *slot = next;
    vec![
        MpvOp::SetPropertyF64Async {
            name: "sub-delay".into(),
            value: next,
        },
        MpvOp::SetPropertyF64Async {
            name: "secondary-sub-delay".into(),
            value: next,
        },
    ]
}

impl PlayerMachine {
    /// Reduces pure playback commands (`TogglePlayback`, `SetAbLoop`, `CycleAbLoop`,
    /// `ClearAbLoop`, `Seek*`, `SetVolume`, `SetSpeed`, `SetAspect`, `SetVideoEq`,
    /// `ApplyVideoEqProfile`, `SetDeinterlace`, `SetAudioChannels`, `SetAudioEqPreset`,
    /// `SetSubStyle`, etc.) into state updates and [`MpvOp`]s without touching `libmpv`.
    pub fn reduce_pure_command(&mut self, command: &Command) -> Option<Result<Vec<MpvOp>>> {
        match command {
            // A-B loop
            Command::SetAbLoop { start, end } => Some(self.reduce_set_ab_loop(*start, *end)),
            Command::CycleAbLoop => Some(self.reduce_cycle_ab_loop()),
            Command::ClearAbLoop => Some(Ok(self.reduce_clear_ab_loop())),

            // Transport & seeking
            Command::TogglePlayback => Some(Ok(self.reduce_toggle_playback())),
            Command::SetPaused(paused) => Some(Ok(self.reduce_set_paused(*paused))),
            Command::SeekRelative(delta) => Some(Ok(self.reduce_seek_relative(*delta))),
            Command::SeekAbsolute(secs) => Some(Ok(self.reduce_seek_absolute(*secs))),
            Command::SeekPercent(p) => Some(Ok(self.reduce_seek_percent(*p, true))),
            Command::SeekPercentFast(p) => Some(Ok(self.reduce_seek_percent(*p, false))),
            Command::FrameStep => Some(Ok(vec![MpvOp::cmd_async(&["frame-step"])])),
            Command::FrameBackStep => Some(Ok(vec![MpvOp::cmd_async(&["frame-back-step"])])),
            Command::SetSpeed(s) => Some(Ok(self.reduce_set_speed(*s))),
            Command::SetLoop(enable) => Some(Ok(self.reduce_set_loop(*enable))),
            Command::NextChapter => unreachable!("next chapter resolved before submission"),
            Command::PrevChapter => Some(Ok(vec![MpvOp::cmd_async(&["add", "chapter", "-1"])])),
            Command::SelectChapter(ix) => Some(Ok(vec![MpvOp::cmd_async(&[
                "set",
                "chapter",
                &ix.to_string(),
            ])])),

            // Audio & volume
            Command::SetMute(muted) => Some(Ok(self.reduce_set_mute(*muted))),
            Command::ToggleMute => Some(Ok(self.reduce_set_mute(!self.state.muted))),
            Command::SetVolume(volume) => Some(Ok(if volume.is_finite() {
                self.apply_volume(*volume)
            } else {
                Vec::new()
            })),
            Command::VolumeBy(delta) => Some(Ok(if delta.is_finite() && *delta != 0. {
                self.apply_volume(self.state.volume + delta)
            } else {
                Vec::new()
            })),
            Command::SetVolumeBoost(enable) => Some(Ok(self.reduce_set_volume_boost(*enable))),
            Command::NextAudio => Some(Ok(vec![MpvOp::cmd_async(&["cycle", "audio"])])),
            Command::SelectAudio(Some(id)) => {
                Some(Ok(vec![MpvOp::cmd_async(&["set", "aid", &id.to_string()])]))
            }
            Command::SelectAudio(None) => Some(Ok(vec![MpvOp::cmd_async(&["set", "aid", "no"])])),
            Command::AudioDelayBy(delta) => Some(Ok(if delta.is_finite() {
                let target = self.state.audio_delay + delta;
                apply_delay(
                    &mut self.state.audio_delay,
                    "audio-delay",
                    target,
                    MAX_AUDIO_DELAY,
                )
            } else {
                Vec::new()
            })),
            Command::SetAudioDelay(d) => Some(Ok(apply_delay(
                &mut self.state.audio_delay,
                "audio-delay",
                if d.is_finite() { *d } else { 0. },
                MAX_AUDIO_DELAY,
            ))),
            Command::SetAudioPitchCorrection(enable) => Some(Ok(vec![MpvOp::cmd_async(&[
                "set",
                "audio-pitch-correction",
                if *enable { "yes" } else { "no" },
            ])])),
            Command::SetAudioDevice(dev) => Some(Ok(self.reduce_set_audio_device(dev))),
            Command::SetAudioChannels(mode) => {
                self.state.audio_channels = *mode;
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "audio-channels",
                    mode.mpv_value(),
                ])]))
            }
            Command::SetAudioPassthrough(mode) => {
                self.state.audio_passthrough = *mode;
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "audio-spdif",
                    mode.mpv_spdif(),
                ])]))
            }
            Command::SetAudioNormalizeDownmix(enable) => {
                self.state.audio_normalize_downmix = *enable;
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "audio-normalize-downmix",
                    if *enable { "yes" } else { "no" },
                ])]))
            }
            Command::SetAudioDownmixLevels {
                center_db,
                surround_db,
                lfe_downmix,
            } => {
                let norm = |raw: f64| {
                    if raw.is_finite() {
                        let rounded = (raw * 10.0).round() / 10.0;
                        let clamped = rounded.clamp(MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB);
                        if clamped.abs() < 0.05 { 0.0 } else { clamped }
                    } else {
                        DEFAULT_AUDIO_MIX_DB
                    }
                };
                let center = norm(*center_db);
                let surround = norm(*surround_db);
                self.state.audio_center_mix_db = center;
                self.state.audio_surround_mix_db = surround;
                self.state.audio_lfe_downmix = *lfe_downmix;
                let opts = audio_swresample_opts(center, surround, *lfe_downmix);
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "audio-swresample-o",
                    &opts,
                ])]))
            }
            Command::SetAudioGainDb(gain_db) => {
                let gain = if gain_db.is_finite() {
                    let rounded = (gain_db * 10.0).round() / 10.0;
                    let clamped = rounded.clamp(MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB);
                    if clamped.abs() < 0.05 { 0.0 } else { clamped }
                } else {
                    DEFAULT_AUDIO_GAIN_DB
                };
                self.state.audio_gain_db = gain;
                let af = crate::player::audio::filter_chain(
                    self.state.audio_eq_preset,
                    gain,
                    self.audio_filter,
                );
                Some(Ok(vec![MpvOp::cmd_async(&["set", "af", &af])]))
            }
            Command::SetAudioEqPreset(preset) => {
                self.state.audio_eq_preset = *preset;
                let af = crate::player::audio::filter_chain(
                    *preset,
                    self.state.audio_gain_db,
                    self.audio_filter,
                );
                Some(Ok(vec![MpvOp::cmd_async(&["set", "af", &af])]))
            }

            // Subtitles
            Command::SetSubVisibility(visible) => {
                Some(Ok(self.reduce_set_sub_visibility(*visible)))
            }
            Command::ToggleSubtitles => Some(Ok(self.reduce_toggle_subtitles())),
            Command::NextSubtitle => Some(Ok(self.reduce_next_subtitle())),
            Command::SelectSubtitle(id) => Some(Ok(self.reduce_select_subtitle(*id))),
            Command::SelectSecondarySubtitle(id) => {
                Some(Ok(self.reduce_select_secondary_subtitle(*id)))
            }
            Command::ToggleSecondarySubtitles => {
                self.supersede_subtitle_visibility(SubtitleSlot::Secondary);
                self.state.secondary_subs_visible = !self.state.secondary_subs_visible;
                Some(Ok(vec![self.secondary_sub_visibility_op()]))
            }
            Command::SubSeekPrev => Some(Ok(vec![MpvOp::cmd_async(&["sub-seek", "-1"])])),
            Command::SubSeekNext => Some(Ok(vec![MpvOp::cmd_async(&["sub-seek", "1"])])),
            Command::SubDelayBy(delta) => Some(Ok(if delta.is_finite() {
                let target = self.state.sub_delay + delta;
                apply_sub_delay(&mut self.state.sub_delay, target, MAX_SUB_DELAY)
            } else {
                Vec::new()
            })),
            Command::SetSubDelay(d) => Some(Ok(apply_sub_delay(
                &mut self.state.sub_delay,
                if d.is_finite() { *d } else { 0. },
                MAX_SUB_DELAY,
            ))),
            Command::SetSubPos(pos) => Some(Ok(self.reduce_set_sub_pos(*pos))),
            Command::SetSecondarySubPos(pos) => Some(Ok(self.reduce_set_secondary_sub_pos(*pos))),
            Command::SetSubStyle {
                font,
                border_size,
                shadow_offset,
                back_opacity,
                ass_override,
            } => Some(Ok(self.reduce_set_sub_style(
                font,
                *border_size,
                *shadow_offset,
                *back_opacity,
                *ass_override,
            ))),

            // Video & capture
            Command::SetDeinterlace(mode) => {
                self.state.deinterlace = *mode;
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "deinterlace",
                    mode.mpv_value(),
                ])]))
            }
            Command::SetAspect(mode) => Some(Ok(self.reduce_set_aspect(*mode))),
            Command::SetVideoEq {
                brightness,
                contrast,
                saturation,
                gamma,
            } => Some(Ok(self.apply_video_eq_values(
                *brightness,
                *contrast,
                *saturation,
                *gamma,
            ))),
            Command::ApplyVideoEqProfile(profile) => {
                let (b, c, s, g) = profile.eq_values();
                Some(Ok(self.apply_video_eq_values(b, c, s, g)))
            }
            Command::ResetVideoEq => Some(Ok(self.apply_video_eq_values(0, 0, 0, 0))),
            Command::Screenshot { path, with_subs } => {
                Some(self.reduce_screenshot(path, *with_subs))
            }

            // Stateful/IO commands handled outside the pure reducer
            Command::LoadSubtitle { .. }
            | Command::RotateMedia(_)
            | Command::ToggleHFlip
            | Command::ToggleVFlip => None,
        }
    }

    fn reduce_set_ab_loop(&self, start: f64, end: f64) -> Result<Vec<MpvOp>> {
        if !(self.is_loaded()
            && !self.state.is_live
            && matches!(self.kind(), Some(Kind::Video | Kind::Audio))
            && start.is_finite()
            && end.is_finite()
            && start >= 0.
            && start < end
            && (self.state.duration <= 0. || end <= self.state.duration))
        {
            return Err(PlayerActionError::InvalidAbRange.into());
        }
        Ok(vec![
            MpvOp::cmd_async(&["set", "ab-loop-b", "no"]),
            MpvOp::SetPropertyF64Async {
                name: "ab-loop-a".into(),
                value: start,
            },
            MpvOp::SetPropertyF64Async {
                name: "ab-loop-b".into(),
                value: end,
            },
            MpvOp::cmd_async(&["set", "ab-loop-count", "inf"]),
        ])
    }

    fn reduce_cycle_ab_loop(&self) -> Result<Vec<MpvOp>> {
        if !(self.is_loaded()
            && !self.state.is_live
            && matches!(self.kind(), Some(Kind::Video | Kind::Audio)))
        {
            return Err(PlayerActionError::NotSeekable.into());
        }
        Ok(vec![MpvOp::cmd_async(&["ab-loop"])])
    }

    fn reduce_clear_ab_loop(&mut self) -> Vec<MpvOp> {
        self.state.ab_start = None;
        self.state.ab_end = None;
        vec![
            MpvOp::cmd_async(&["set", "ab-loop-b", "no"]),
            MpvOp::cmd_async(&["set", "ab-loop-a", "no"]),
        ]
    }

    fn reduce_toggle_playback(&self) -> Vec<MpvOp> {
        if self.state.ended {
            vec![
                MpvOp::cmd_async(&["seek", "0", "absolute+exact"]),
                MpvOp::cmd_async(&["set", "pause", "no"]),
            ]
        } else {
            vec![MpvOp::cmd_async(&["cycle", "pause"])]
        }
    }

    fn reduce_set_paused(&self, paused: bool) -> Vec<MpvOp> {
        if !paused && self.state.ended {
            vec![
                MpvOp::cmd_async(&["seek", "0", "absolute+exact"]),
                MpvOp::cmd_async(&["set", "pause", "no"]),
            ]
        } else {
            vec![MpvOp::cmd_async(&[
                "set",
                "pause",
                if paused { "yes" } else { "no" },
            ])]
        }
    }

    fn reduce_seek_relative(&mut self, delta: f64) -> Vec<MpvOp> {
        if !delta.is_finite() {
            return Vec::new();
        }
        if self.is_loaded() && !self.state.is_live {
            let raw_next = self.state.time_pos + delta;
            if !raw_next.is_finite() {
                return Vec::new();
            }
            let next = raw_next.max(0.);
            self.state.time_pos = if self.state.duration > 0. {
                next.min(self.state.duration)
            } else {
                next
            };
        }
        vec![MpvOp::cmd_async(&[
            "seek",
            &delta.to_string(),
            "relative+exact",
        ])]
    }

    fn reduce_seek_absolute(&self, secs: f64) -> Vec<MpvOp> {
        if !secs.is_finite() {
            return Vec::new();
        }
        vec![MpvOp::cmd_async(&[
            "seek",
            &secs.max(0.).to_string(),
            "absolute+exact",
        ])]
    }

    fn reduce_seek_percent(&self, percent: f64, exact: bool) -> Vec<MpvOp> {
        if !percent.is_finite() {
            return Vec::new();
        }
        let pct = percent.clamp(0., 100.);
        let duration = self.state.duration;
        // mpv's queue_seek discards relative input behind a queued percentage seek.
        // Seconds let a subsequent arrow key combine with the last click, even while
        // a previous frame is decoding.
        let seconds =
            self.is_loaded() && !self.state.is_live && duration.is_finite() && duration > 0.;
        let value = if seconds { pct / 100. * duration } else { pct };
        let flags = match (seconds, exact) {
            (true, true) => "absolute+exact",
            (true, false) => "absolute+keyframes",
            (false, true) => "absolute-percent+exact",
            (false, false) => "absolute-percent+keyframes",
        };
        vec![MpvOp::cmd_async(&["seek", &value.to_string(), flags])]
    }

    fn reduce_set_speed(&mut self, speed: f64) -> Vec<MpvOp> {
        if !speed.is_finite() {
            return Vec::new();
        }
        let clamped = speed.clamp(MIN_SPEED, MAX_SPEED);
        vec![MpvOp::SetSpeed(clamped)]
    }

    fn reduce_set_loop(&mut self, enable: bool) -> Vec<MpvOp> {
        let effective = enable && !self.state.is_live;
        self.state.loop_file = effective;
        vec![MpvOp::cmd_async(&[
            "set",
            "loop-file",
            if effective { "inf" } else { "no" },
        ])]
    }

    fn reduce_set_mute(&mut self, muted: bool) -> Vec<MpvOp> {
        self.state.muted = muted;
        vec![MpvOp::cmd_async(&[
            "set",
            "mute",
            if muted { "yes" } else { "no" },
        ])]
    }

    fn apply_volume(&mut self, target: f64) -> Vec<MpvOp> {
        let max_vol = self.state.max_volume.max(DEFAULT_MAX_VOLUME);
        let clamped = target.clamp(0., max_vol);
        self.state.volume = clamped;
        let mut ops = Vec::new();
        if clamped > 0. && self.state.muted {
            self.state.muted = false;
            ops.push(MpvOp::cmd_async(&["set", "mute", "no"]));
        }
        ops.push(MpvOp::SetPropertyF64Async {
            name: "volume".into(),
            value: ui_volume_to_mpv(clamped),
        });
        ops
    }

    fn reduce_set_volume_boost(&mut self, enable: bool) -> Vec<MpvOp> {
        let max_vol = if enable {
            BOOST_MAX_VOLUME
        } else {
            DEFAULT_MAX_VOLUME
        };
        self.state.max_volume = max_vol;
        let max_vol_str = format!("{max_vol:.0}");
        let mut ops = vec![MpvOp::cmd_async(&["set", "volume-max", &max_vol_str])];
        if !enable && self.state.volume > DEFAULT_MAX_VOLUME {
            self.state.volume = DEFAULT_MAX_VOLUME;
            ops.push(MpvOp::SetPropertyF64Async {
                name: "volume".into(),
                value: DEFAULT_MAX_VOLUME,
            });
        }
        ops
    }

    fn reduce_set_audio_device(&mut self, dev: &str) -> Vec<MpvOp> {
        let clean = sanitize_audio_device(dev);
        self.state.audio_device.clone_from(&clean);
        vec![MpvOp::cmd_async(&["set", "audio-device", &clean])]
    }

    fn reduce_set_sub_visibility(&mut self, visible: bool) -> Vec<MpvOp> {
        self.supersede_subtitle_visibility(SubtitleSlot::Primary);
        self.state.subs_visible = visible;
        vec![self.sub_visibility_op()]
    }

    /// The only place that decides whether mpv draws the primary subtitle.
    pub(in crate::player) fn sub_visibility_op(&self) -> MpvOp {
        let drawn = self.state.subs_visible && !self.subs_withheld;
        MpvOp::cmd_async(&["set", "sub-visibility", if drawn { "yes" } else { "no" }])
    }

    /// The only place that decides whether mpv draws the secondary subtitle.
    pub(in crate::player) fn secondary_sub_visibility_op(&self) -> MpvOp {
        let drawn = self.state.secondary_subs_visible && !self.subs_withheld;
        MpvOp::cmd_async(&[
            "set",
            "secondary-sub-visibility",
            if drawn { "yes" } else { "no" },
        ])
    }

    /// Keeps both subtitle slots out of the picture while the host shows text elsewhere.
    /// The user's own choices stay in `subs_visible` / `secondary_subs_visible`.
    pub fn withhold_subtitles(&mut self, withheld: bool) -> Vec<MpvOp> {
        if self.subs_withheld == withheld {
            return Vec::new();
        }
        self.subs_withheld = withheld;
        vec![self.sub_visibility_op(), self.secondary_sub_visibility_op()]
    }

    fn reduce_toggle_subtitles(&mut self) -> Vec<MpvOp> {
        let has_primary = self.selected_primary_subtitle_id().is_some();
        let has_secondary = !self.state.secondary_sub.is_empty();
        let next = if has_primary || has_secondary {
            let primary_on = has_primary && self.state.subs_visible;
            let secondary_on = has_secondary && self.state.secondary_subs_visible;
            !(primary_on || secondary_on)
        } else {
            !self.state.subs_visible
        };
        self.supersede_subtitle_visibility(SubtitleSlot::Primary);
        self.supersede_subtitle_visibility(SubtitleSlot::Secondary);
        self.state.subs_visible = next;
        self.state.secondary_subs_visible = next;
        vec![self.sub_visibility_op(), self.secondary_sub_visibility_op()]
    }

    pub(in crate::player) fn reduce_select_subtitle(&mut self, id: Option<i64>) -> Vec<MpvOp> {
        self.supersede_subtitle_selection(SubtitleSlot::Primary);
        match id {
            Some(id) => self.assign_subtitle_to_slot(SubtitleSlot::Primary, id, true),
            None => {
                self.clear_primary_subtitle_selected();
                vec![MpvOp::cmd_async(&["set", "sid", "no"])]
            }
        }
    }

    fn reduce_next_subtitle(&mut self) -> Vec<MpvOp> {
        self.supersede_subtitle_selection(SubtitleSlot::Primary);
        let mut ops = Vec::new();
        if !self.state.subs_visible {
            ops.extend(self.reduce_set_sub_visibility(true));
        }
        ops.push(MpvOp::cmd_async(&["cycle", "sub"]));
        ops
    }

    pub(in crate::player) fn reduce_select_secondary_subtitle(
        &mut self,
        id: Option<i64>,
    ) -> Vec<MpvOp> {
        self.supersede_subtitle_selection(SubtitleSlot::Secondary);
        match id {
            Some(id) => self.assign_subtitle_to_slot(SubtitleSlot::Secondary, id, true),
            None => {
                self.state.secondary_sub.clear();
                vec![MpvOp::cmd_async(&["set", "secondary-sid", "no"])]
            }
        }
    }

    fn reduce_set_sub_pos(&mut self, pos: i64) -> Vec<MpvOp> {
        let clamped = pos.clamp(MIN_SUB_POS, MAX_SUB_POS);
        self.state.sub_pos = clamped;
        vec![MpvOp::cmd_async(&["set", "sub-pos", &clamped.to_string()])]
    }

    fn reduce_set_secondary_sub_pos(&mut self, pos: i64) -> Vec<MpvOp> {
        let clamped = pos.clamp(MIN_SUB_POS, MAX_SUB_POS);
        self.state.secondary_sub_pos = clamped;
        vec![MpvOp::cmd_async(&[
            "set",
            "secondary-sub-pos",
            &clamped.to_string(),
        ])]
    }

    fn reduce_set_sub_style(
        &self,
        font: &str,
        border_size: f64,
        shadow_offset: f64,
        back_opacity: u8,
        ass_override: AssOverride,
    ) -> Vec<MpvOp> {
        let clean_font = sanitize_sub_font(font);
        let mpv_font = if clean_font.is_empty() {
            "sans-serif"
        } else {
            clean_font.as_str()
        };
        let border = if border_size.is_finite() {
            border_size.clamp(MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE)
        } else {
            DEFAULT_SUB_BORDER_SIZE
        };
        let shadow = if shadow_offset.is_finite() {
            shadow_offset.clamp(MIN_SUB_SHADOW_OFFSET, MAX_SUB_SHADOW_OFFSET)
        } else {
            DEFAULT_SUB_SHADOW_OFFSET
        };
        let back_color = sub_back_color_hex(back_opacity);
        vec![
            MpvOp::cmd_async(&["set", "sub-font", mpv_font]),
            MpvOp::SetPropertyF64Async {
                name: "sub-border-size".into(),
                value: border,
            },
            MpvOp::SetPropertyF64Async {
                name: "sub-shadow-offset".into(),
                value: shadow,
            },
            MpvOp::cmd_async(&["set", "sub-back-color", &back_color]),
            MpvOp::cmd_async(&["set", "sub-ass-override", ass_override.mpv_value()]),
            MpvOp::cmd_async(&[
                "set",
                "secondary-sub-ass-override",
                ass_override.secondary_mpv_value(),
            ]),
        ]
    }

    fn reduce_set_aspect(&mut self, mode: AspectMode) -> Vec<MpvOp> {
        self.state.aspect = mode;
        let (aspect_str, panscan) = match mode {
            AspectMode::Original => ("no", 0.),
            AspectMode::Ratio16x9 => ("16:9", 0.),
            AspectMode::Ratio4x3 => ("4:3", 0.),
            AspectMode::Ratio21x9 => ("21:9", 0.),
            AspectMode::FillCrop => ("no", 1.),
        };
        vec![
            MpvOp::cmd_async(&["set", "video-aspect-override", aspect_str]),
            MpvOp::SetPropertyF64Async {
                name: "panscan".into(),
                value: panscan,
            },
        ]
    }

    fn apply_video_eq_values(
        &mut self,
        brightness: i64,
        contrast: i64,
        saturation: i64,
        gamma: i64,
    ) -> Vec<MpvOp> {
        let (b, c, s, g) = (
            brightness.clamp(-MAX_VIDEO_EQ, MAX_VIDEO_EQ),
            contrast.clamp(-MAX_VIDEO_EQ, MAX_VIDEO_EQ),
            saturation.clamp(-MAX_VIDEO_EQ, MAX_VIDEO_EQ),
            gamma.clamp(-MAX_VIDEO_EQ, MAX_VIDEO_EQ),
        );
        self.state.eq_brightness = b;
        self.state.eq_contrast = c;
        self.state.eq_saturation = s;
        self.state.eq_gamma = g;
        vec![
            MpvOp::SetPropertyF64Async {
                name: "brightness".into(),
                value: b as f64,
            },
            MpvOp::SetPropertyF64Async {
                name: "contrast".into(),
                value: c as f64,
            },
            MpvOp::SetPropertyF64Async {
                name: "saturation".into(),
                value: s as f64,
            },
            MpvOp::SetPropertyF64Async {
                name: "gamma".into(),
                value: g as f64,
            },
        ]
    }

    fn reduce_screenshot(&mut self, path: &Path, with_subs: bool) -> Result<Vec<MpvOp>> {
        // The compositor owns the current pixels. Asking an idle mpv
        // instance for a screenshot can never capture this photo.
        if matches!(self.source, MediaSourceState::NativePhoto { .. }) {
            return Err(anyhow::anyhow!("no mpv frame for a native photo"));
        }
        if self.pending_screenshots.len() >= MAX_PENDING_SCREENSHOTS {
            return Err(anyhow::anyhow!("too many screenshots already in flight"));
        }
        let target = mpv_path(path)?;
        let receipt = self.receipts.next()?;
        let flags = if with_subs { "subtitles" } else { "video" };
        self.pending_screenshots.push(PendingScreenshot {
            id: receipt,
            path: path.to_path_buf(),
            barrier_receipt: None,
        });
        self.last_screenshot_receipt = Some(receipt);
        Ok(vec![MpvOp::ScreenshotWithReply {
            receipt,
            path: target.to_owned(),
            flags,
        }])
    }
}
