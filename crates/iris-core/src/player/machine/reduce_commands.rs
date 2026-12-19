//! Pure command reducers on [`PlayerMachine`], emitting declarative [`MpvOp`]s
//! without calling `libmpv` directly.

use anyhow::Result;

use crate::library::Kind;
use crate::player::machine::{MpvOp, PlayerMachine};
use crate::player::model::{AspectMode, Command, PlayerActionError};
use crate::player::mpv_path;
use crate::settings::{
    BOOST_MAX_VOLUME, DEFAULT_MAX_VOLUME, DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_SHADOW_OFFSET,
    MAX_AUDIO_DELAY, MAX_SPEED, MAX_SUB_BORDER_SIZE, MAX_SUB_DELAY, MAX_SUB_POS,
    MAX_SUB_SHADOW_OFFSET, MAX_VIDEO_EQ, MIN_SPEED, MIN_SUB_BORDER_SIZE, MIN_SUB_POS,
    MIN_SUB_SHADOW_OFFSET, sanitize_sub_font, sub_back_color_hex,
};

impl PlayerMachine {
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

    /// Reduces pure playback commands (`TogglePlayback`, `SetAbLoop`, `CycleAbLoop`,
    /// `ClearAbLoop`, `Seek*`, `SetVolume`, `SetSpeed`, `SetAspect`, `SetVideoEq`,
    /// `ApplyVideoEqProfile`, `SetDeinterlace`, `SetAudioChannels`, `SetAudioEqPreset`,
    /// `SetSubStyle`, etc.) into state updates and [`MpvOp`]s without touching `libmpv`.
    pub fn reduce_pure_command(&mut self, command: &Command) -> Option<Result<Vec<MpvOp>>> {
        match command {
            Command::SetAbLoop { start, end } => {
                if !(self.state.loaded
                    && !self.state.is_live
                    && matches!(self.kind(), Some(Kind::Video | Kind::Audio))
                    && start.is_finite()
                    && end.is_finite()
                    && *start >= 0.
                    && start < end
                    && (self.state.duration <= 0. || *end <= self.state.duration))
                {
                    return Some(Err(PlayerActionError::InvalidAbRange.into()));
                }
                Some(Ok(vec![
                    MpvOp::cmd_async(&["set", "ab-loop-b", "no"]),
                    MpvOp::SetPropertyF64Async {
                        name: "ab-loop-a".into(),
                        value: *start,
                    },
                    MpvOp::SetPropertyF64Async {
                        name: "ab-loop-b".into(),
                        value: *end,
                    },
                    MpvOp::cmd_async(&["set", "ab-loop-count", "inf"]),
                ]))
            }
            Command::CycleAbLoop => {
                if !(self.state.loaded
                    && !self.state.is_live
                    && matches!(self.kind(), Some(Kind::Video | Kind::Audio)))
                {
                    return Some(Err(PlayerActionError::NotSeekable.into()));
                }
                Some(Ok(vec![MpvOp::cmd_async(&["ab-loop"])]))
            }
            Command::ClearAbLoop => {
                self.state.ab_start = None;
                self.state.ab_end = None;
                Some(Ok(vec![
                    MpvOp::cmd_async(&["set", "ab-loop-b", "no"]),
                    MpvOp::cmd_async(&["set", "ab-loop-a", "no"]),
                ]))
            }
            Command::TogglePlayback => {
                if self.state.ended {
                    Some(Ok(vec![
                        MpvOp::cmd_async(&["seek", "0", "absolute+exact"]),
                        MpvOp::cmd_async(&["set", "pause", "no"]),
                    ]))
                } else {
                    Some(Ok(vec![MpvOp::cmd_async(&["cycle", "pause"])]))
                }
            }
            Command::SetPaused(paused) => {
                if !*paused && self.state.ended {
                    Some(Ok(vec![
                        MpvOp::cmd_async(&["seek", "0", "absolute+exact"]),
                        MpvOp::cmd_async(&["set", "pause", "no"]),
                    ]))
                } else {
                    Some(Ok(vec![MpvOp::cmd_async(&[
                        "set",
                        "pause",
                        if *paused { "yes" } else { "no" },
                    ])]))
                }
            }
            Command::SeekRelative(s) => {
                if !s.is_finite() {
                    return Some(Ok(Vec::new()));
                }
                if self.state.loaded && !self.state.is_live {
                    let raw_next = self.state.time_pos + s;
                    if !raw_next.is_finite() {
                        return Some(Ok(Vec::new()));
                    }
                    let next = raw_next.max(0.);
                    self.state.time_pos = if self.state.duration > 0. {
                        next.min(self.state.duration)
                    } else {
                        next
                    };
                }
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "seek",
                    &s.to_string(),
                    "relative+exact",
                ])]))
            }
            Command::SeekAbsolute(s) => {
                if !s.is_finite() {
                    return Some(Ok(Vec::new()));
                }
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "seek",
                    &s.max(0.).to_string(),
                    "absolute+exact",
                ])]))
            }
            Command::SeekPercent(p) | Command::SeekPercentFast(p) => {
                if !p.is_finite() {
                    return Some(Ok(Vec::new()));
                }
                let pct = p.clamp(0., 100.);
                let exact = matches!(command, Command::SeekPercent(_));
                let duration = self.state.duration;
                // mpv's queue_seek discards relative input behind a queued
                // percentage seek. Seconds let a subsequent arrow key combine
                // with the last click, even while a previous frame is decoding.
                let seconds = self.state.loaded
                    && !self.state.is_live
                    && duration.is_finite()
                    && duration > 0.;
                let value = if seconds { pct / 100. * duration } else { pct };
                let flags = match (seconds, exact) {
                    (true, true) => "absolute+exact",
                    (true, false) => "absolute+keyframes",
                    (false, true) => "absolute-percent+exact",
                    (false, false) => "absolute-percent+keyframes",
                };
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "seek",
                    &value.to_string(),
                    flags,
                ])]))
            }
            Command::FrameStep => Some(Ok(vec![MpvOp::cmd_async(&["frame-step"])])),
            Command::FrameBackStep => Some(Ok(vec![MpvOp::cmd_async(&["frame-back-step"])])),
            Command::ToggleMute => Some(Ok(vec![MpvOp::cmd_async(&["cycle", "mute"])])),
            Command::SetVolume(volume) => {
                if !volume.is_finite() {
                    return Some(Ok(Vec::new()));
                }
                let max_vol = self.state.max_volume.max(DEFAULT_MAX_VOLUME);
                let clamped = volume.clamp(0., max_vol);
                self.state.volume = clamped;
                let mut ops = Vec::new();
                if clamped > 0. && self.state.muted {
                    self.state.muted = false;
                    ops.push(MpvOp::cmd_async(&["set", "mute", "no"]));
                }
                ops.push(MpvOp::SetPropertyF64Async {
                    name: "volume".into(),
                    value: clamped,
                });
                Some(Ok(ops))
            }
            Command::VolumeBy(delta) => {
                if !delta.is_finite() || *delta == 0. {
                    return Some(Ok(Vec::new()));
                }
                let max_vol = self.state.max_volume.max(DEFAULT_MAX_VOLUME);
                let next = (self.state.volume + delta).clamp(0., max_vol);
                self.state.volume = next;
                let mut ops = Vec::new();
                if next > 0. && self.state.muted {
                    self.state.muted = false;
                    ops.push(MpvOp::cmd_async(&["set", "mute", "no"]));
                }
                ops.push(MpvOp::SetPropertyF64Async {
                    name: "volume".into(),
                    value: next,
                });
                Some(Ok(ops))
            }
            Command::SetVolumeBoost(enable) => {
                let max_vol = if *enable {
                    BOOST_MAX_VOLUME
                } else {
                    DEFAULT_MAX_VOLUME
                };
                self.state.max_volume = max_vol;
                let mut ops = vec![MpvOp::cmd_async(&[
                    "set",
                    "volume-max",
                    if *enable { "150" } else { "100" },
                ])];
                if !*enable && self.state.volume > DEFAULT_MAX_VOLUME {
                    self.state.volume = DEFAULT_MAX_VOLUME;
                    ops.push(MpvOp::SetPropertyF64Async {
                        name: "volume".into(),
                        value: DEFAULT_MAX_VOLUME,
                    });
                }
                Some(Ok(ops))
            }
            Command::SetSpeed(s) => {
                if !s.is_finite() {
                    return Some(Ok(Vec::new()));
                }
                let clamped = s.clamp(MIN_SPEED, MAX_SPEED);
                self.state.speed = clamped;
                Some(Ok(vec![MpvOp::SetPropertyF64Async {
                    name: "speed".into(),
                    value: clamped,
                }]))
            }
            Command::ToggleSubtitles => {
                Some(Ok(vec![MpvOp::cmd_async(&["cycle", "sub-visibility"])]))
            }
            Command::NextSubtitle => {
                let mut ops = Vec::new();
                if !self.state.subs_visible {
                    ops.push(MpvOp::cmd_async(&["set", "sub-visibility", "yes"]));
                }
                ops.push(MpvOp::cmd_async(&["cycle", "sub"]));
                Some(Ok(ops))
            }
            Command::SelectSubtitle(Some(id)) => Some(Ok(vec![
                MpvOp::cmd_async(&["set", "sid", &id.to_string()]),
                MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            ])),
            Command::SelectSubtitle(None) => {
                Some(Ok(vec![MpvOp::cmd_async(&["set", "sub-visibility", "no"])]))
            }
            Command::SelectSecondarySubtitle(Some(id)) => {
                let id_str = id.to_string();
                self.state.secondary_sub.clone_from(&id_str);
                self.state.secondary_subs_visible = true;
                Some(Ok(vec![
                    MpvOp::cmd_async(&["set", "secondary-sid", &id_str]),
                    MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
                ]))
            }
            Command::SelectSecondarySubtitle(None) => {
                self.state.secondary_sub.clear();
                Some(Ok(vec![MpvOp::cmd_async(&["set", "secondary-sid", "no"])]))
            }
            Command::ToggleSecondarySubtitles => Some(Ok(vec![MpvOp::cmd_async(&[
                "cycle",
                "secondary-sub-visibility",
            ])])),
            Command::SubSeekPrev => Some(Ok(vec![MpvOp::cmd_async(&["sub-seek", "-1"])])),
            Command::SubSeekNext => Some(Ok(vec![MpvOp::cmd_async(&["sub-seek", "1"])])),
            Command::SubDelayBy(delta) => {
                if !delta.is_finite() {
                    return Some(Ok(Vec::new()));
                }
                let next = (((self.state.sub_delay + delta) * 100.).round() / 100.)
                    .clamp(-MAX_SUB_DELAY, MAX_SUB_DELAY);
                self.state.sub_delay = next;
                Some(Ok(vec![MpvOp::SetPropertyF64Async {
                    name: "sub-delay".into(),
                    value: next,
                }]))
            }
            Command::SetSubDelay(d) => {
                let next = if d.is_finite() {
                    ((d * 100.).round() / 100.).clamp(-MAX_SUB_DELAY, MAX_SUB_DELAY)
                } else {
                    0.
                };
                self.state.sub_delay = next;
                Some(Ok(vec![MpvOp::SetPropertyF64Async {
                    name: "sub-delay".into(),
                    value: next,
                }]))
            }
            Command::SetSubPos(pos) => {
                let clamped = (*pos).clamp(MIN_SUB_POS, MAX_SUB_POS);
                self.state.sub_pos = clamped;
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "sub-pos",
                    &clamped.to_string(),
                ])]))
            }
            Command::SetSubStyle {
                font,
                border_size,
                shadow_offset,
                back_opacity,
                ass_override,
            } => {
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
                let back_color = sub_back_color_hex(*back_opacity);
                Some(Ok(vec![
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
                ]))
            }
            Command::NextAudio => Some(Ok(vec![MpvOp::cmd_async(&["cycle", "audio"])])),
            Command::SelectAudio(Some(id)) => {
                Some(Ok(vec![MpvOp::cmd_async(&["set", "aid", &id.to_string()])]))
            }
            Command::SelectAudio(None) => Some(Ok(vec![MpvOp::cmd_async(&["set", "aid", "no"])])),
            Command::AudioDelayBy(delta) => {
                if !delta.is_finite() {
                    return Some(Ok(Vec::new()));
                }
                let next = (((self.state.audio_delay + delta) * 100.).round() / 100.)
                    .clamp(-MAX_AUDIO_DELAY, MAX_AUDIO_DELAY);
                self.state.audio_delay = next;
                Some(Ok(vec![MpvOp::SetPropertyF64Async {
                    name: "audio-delay".into(),
                    value: next,
                }]))
            }
            Command::SetAudioDelay(d) => {
                let next = if d.is_finite() {
                    ((d * 100.).round() / 100.).clamp(-MAX_AUDIO_DELAY, MAX_AUDIO_DELAY)
                } else {
                    0.
                };
                self.state.audio_delay = next;
                Some(Ok(vec![MpvOp::SetPropertyF64Async {
                    name: "audio-delay".into(),
                    value: next,
                }]))
            }
            Command::SetAudioPitchCorrection(enable) => Some(Ok(vec![MpvOp::cmd_async(&[
                "set",
                "audio-pitch-correction",
                if *enable { "yes" } else { "no" },
            ])])),
            Command::SetAudioDevice(dev) => {
                let clean = if dev.trim().is_empty() || dev.chars().any(char::is_control) {
                    "auto".into()
                } else {
                    dev.trim().to_string()
                };
                self.state.audio_device.clone_from(&clean);
                Some(Ok(vec![MpvOp::cmd_async(&["set", "audio-device", &clean])]))
            }
            Command::SetDeinterlace(mode) => {
                self.state.deinterlace = *mode;
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "deinterlace",
                    mode.mpv_value(),
                ])]))
            }
            Command::SetAudioChannels(mode) => {
                self.state.audio_channels = *mode;
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "audio-channels",
                    mode.mpv_value(),
                ])]))
            }
            Command::SetAudioEqPreset(preset) => {
                self.state.audio_eq_preset = *preset;
                Some(Ok(vec![MpvOp::cmd_async(&["set", "af", preset.mpv_af()])]))
            }
            Command::SetLoop(enable) => {
                let effective = *enable && !self.state.is_live;
                self.state.loop_file = effective;
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "set",
                    "loop-file",
                    if effective { "inf" } else { "no" },
                ])]))
            }
            Command::SetAspect(mode) => {
                self.state.aspect = *mode;
                let (aspect_str, panscan) = match mode {
                    AspectMode::Original => ("no", 0.),
                    AspectMode::Ratio16x9 => ("16:9", 0.),
                    AspectMode::Ratio4x3 => ("4:3", 0.),
                    AspectMode::Ratio21x9 => ("21:9", 0.),
                    AspectMode::FillCrop => ("no", 1.),
                };
                Some(Ok(vec![
                    MpvOp::cmd_async(&["set", "video-aspect-override", aspect_str]),
                    MpvOp::SetPropertyF64Async {
                        name: "panscan".into(),
                        value: panscan,
                    },
                ]))
            }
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
            Command::NextChapter => Some(Ok(vec![MpvOp::cmd_async(&["add", "chapter", "1"])])),
            Command::PrevChapter => Some(Ok(vec![MpvOp::cmd_async(&["add", "chapter", "-1"])])),
            Command::SelectChapter(ix) => Some(Ok(vec![MpvOp::cmd_async(&[
                "set",
                "chapter",
                &ix.to_string(),
            ])])),
            Command::Screenshot { path, with_subs } => {
                // The compositor owns the current pixels. Asking an idle mpv
                // instance for a screenshot can never capture this photo.
                if matches!(self.source, super::MediaSourceState::NativePhoto { .. }) {
                    return Some(Err(anyhow::anyhow!("no mpv frame for a native photo")));
                }
                let target = match mpv_path(path) {
                    Ok(t) => t,
                    Err(e) => return Some(Err(e)),
                };
                let flags = if *with_subs { "subtitles" } else { "video" };
                Some(Ok(vec![MpvOp::cmd_async(&[
                    "screenshot-to-file",
                    target,
                    flags,
                ])]))
            }
            Command::LoadSubtitle(_)
            | Command::RotateMedia(_)
            | Command::ToggleHFlip
            | Command::ToggleVFlip => None,
        }
    }
}
