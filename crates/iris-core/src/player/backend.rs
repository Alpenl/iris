//! Hardened `libmpv` instance initialization, property observation, event pump,
//! and backend command/filter execution on [`Session`].

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use iris_mpv::{Event, Format, Mpv};

use crate::library::Kind;
use crate::photo::MAX_SIDE;
use crate::settings::{Hwdec, MAX_SUB_SCALE, MIN_SUB_SCALE, OnEof, Settings, SubLang};

use super::machine::{FailedTransport, LoadedTransport, MediaSourceState, OpeningTransport};
use super::model::{
    AspectMode, Command, PlayerActionError, RemoteMediaRequest, sanitize_audio_device,
};
use super::scoped::ScopedPlayback;
use super::{MonitorLutFilter, PhotoResolution, Session};
mod commands;
mod pump;
mod references;
#[cfg(test)]
pub(in crate::player) use pump::HLS_PROBE_TEST_LOCK;
pub(super) use pump::{EventPump, active_playlist_entry_id, spawn_event_pump};
use pump::{HOOK_LOAD, HOOK_PRELOADED, prop};

// Dynamic property subscriptions below audio::OBSERVER_BASE are reserved for
// one playloop observation per accepted frame/subtitle step.
pub(super) const STEP_OBSERVER_BASE: u64 = 1 << 62;

pub(in crate::player) fn disable_hls_policy(mpv: &Mpv) -> Result<()> {
    references::disable_hls(mpv)
}

/// Infers whether the linked `libmpv` was compiled with native Matroska zlib
/// decompression (`HAVE_ZLIB=1`) from its `mpv-configuration` build string.
pub(super) fn mpv_config_has_zlib(config: &str) -> bool {
    let mut explicit_zlib: Option<bool> = None;
    let mut auto_features_disabled = false;
    for raw in config.split_whitespace() {
        let token = raw.trim_matches(|c| c == '\'' || c == '"');
        match token {
            "-Dzlib=enabled" | "--enable-zlib" => explicit_zlib = Some(true),
            "-Dzlib=disabled" | "--disable-zlib" => explicit_zlib = Some(false),
            "-Dauto_features=disabled" | "--auto-features=disabled" => {
                auto_features_disabled = true;
            }
            _ => {}
        }
    }
    match explicit_zlib {
        Some(enabled) => enabled,
        None => !auto_features_disabled,
    }
}

pub(super) fn mpv_supports_zlib(mpv: &Mpv) -> bool {
    mpv.get_property_string("mpv-configuration")
        .ok()
        .is_none_or(|cfg| mpv_config_has_zlib(&cfg))
}

fn is_matroska_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("mkv")
        || ext.eq_ignore_ascii_case("mka")
        || ext.eq_ignore_ascii_case("mks")
        || ext.eq_ignore_ascii_case("mk3d")
        || ext.eq_ignore_ascii_case("webm")
}

pub(super) fn is_matroska_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(is_matroska_ext)
}

pub(super) fn is_matroska_remote(url: &url::Url, title: &str) -> bool {
    let url_matches = url
        .path_segments()
        .and_then(|mut segs| segs.next_back())
        .and_then(|seg| seg.rsplit_once('.'))
        .map(|(_, ext)| ext)
        .is_some_and(is_matroska_ext);
    url_matches
        || title
            .rsplit_once('.')
            .map(|(_, ext)| ext)
            .is_some_and(is_matroska_ext)
}

pub(super) fn create() -> Result<Arc<Mpv>> {
    create_with_options(false, false)
}

pub(super) fn create_headless(paused: bool) -> Result<Arc<Mpv>> {
    create_with_options(true, paused)
}

/// PCM output runs without a playback clock. Block teardown at on_unload
/// until this decoder's event loop has consumed FileLoaded and checked the
/// track and duration. A short clip can otherwise reach EOF and reset aid first.
pub(super) fn initialize_pcm_output(mpv: &mut Mpv, path: &Path, sample_rate: u32) -> Result<()> {
    mpv.set_option("ao", "pcm")?;
    mpv.set_option("ao-pcm-waveheader", "no")?;
    mpv.set_option("ao-pcm-file", path.to_str().context("invalid temp path")?)?;
    mpv.set_option("audio-format", "s16")?;
    mpv.set_option("audio-channels", "mono")?;
    mpv.set_option("audio-samplerate", &sample_rate.to_string())?;
    mpv.initialize()?;
    mpv.add_hook(0, "on_unload")?;
    Ok(())
}

pub(super) fn poll_pcm(mpv: &Mpv, timeout: f64) -> Result<Option<Event>> {
    match mpv.wait_event(timeout) {
        Some(Event::Hook { id, .. }) => {
            // SAFETY: This private decoder has only the unload hook. Its id was
            // just dequeued from the same handle and is continued exactly once.
            unsafe { mpv.continue_hook(id)? };
            Ok(None)
        }
        event => Ok(event),
    }
}

/// Disables mpv's optional built-in scripts and UI overlays, ignoring `-5`
/// (`MPV_ERROR_OPTION_NOT_FOUND`) for options absent in older/minimal libmpv builds.
pub(super) fn disable_optional_mpv_scripts(mpv: &mut Mpv) -> Result<()> {
    for option in [
        "load-scripts",
        "osc",
        "ytdl",
        "load-stats-overlay",
        "load-console",
        "load-select",
        "load-positioning",
        "load-context-menu",
        "load-commands",
        "load-auto-profiles",
    ] {
        match mpv.set_option(option, "no") {
            Ok(()) => {}
            Err(e) if e.code == -5 => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Lightweight in-memory read-ahead cache applied per-file to local video/audio
/// loads so `libmpv` batches disk reads instead of issuing ~128 KiB reads every
/// second (`cache=auto` disables caching for local files by default).
pub(super) const LOCAL_MEDIA_CACHE_OPTIONS: [(&str, &str); 4] = [
    ("cache", "yes"),
    ("cache-on-disk", "no"),
    ("demuxer-max-bytes", "32MiB"),
    ("demuxer-readahead-secs", "20"),
];

fn create_with_options(headless: bool, paused: bool) -> Result<Arc<Mpv>> {
    let mut mpv = Mpv::create()?;
    for (k, v) in [
        ("vo", if headless { "null" } else { "libmpv" }),
        ("hwdec", "auto-safe"),
        ("keep-open", "yes"),
        ("idle", "yes"),
        ("image-display-duration", "inf"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("config", "no"),
        ("cache-on-disk", "no"),
        ("volume-max", "100"),
        ("terminal", "no"),
        ("access-references", "no"),
        ("sub-auto", "fuzzy"),
        (
            "slang",
            "zh-Hans,zh-CN,chs,sc,zh,chi,zho,zh-Hant,zh-TW,cht,tc,en,eng",
        ),
        ("subs-fallback", "yes"),
    ] {
        mpv.set_option(k, v)?;
    }
    // Objective Windows D3D11VA upstream adaptation (#391): mpv defaults `hwdec-threads` to 4
    // for `d3d11va`, running FFmpeg H.264/HEVC frame-threading against a single hardware
    // `ID3D11VideoContext`. Pinning to 1 thread avoids intermittent DPB reference-frame
    // corruption on Windows 11 WDDM drivers without throttling GPU decode throughput.
    #[cfg(target_os = "windows")]
    match mpv.set_option("hwdec-threads", "1") {
        Ok(()) => {}
        Err(e) if e.code == -5 => {}
        Err(e) => return Err(e.into()),
    }
    if headless {
        mpv.set_option("ao", "null")?;
        if paused {
            mpv.set_option("pause", "yes")?;
        }
    }
    disable_optional_mpv_scripts(&mut mpv)?;
    mpv.initialize()?;
    mpv.request_log_messages("warn")?;
    for (id, name, format) in [
        (prop::TIME_POS, "time-pos", Format::Double),
        (prop::DURATION, "duration", Format::Double),
        (prop::PAUSE, "pause", Format::Flag),
        (prop::VOLUME, "volume", Format::Double),
        (prop::SPEED, "speed", Format::Double),
        (prop::VIDEO_W, "video-out-params/dw", Format::Int),
        (prop::VIDEO_H, "video-out-params/dh", Format::Int),
        (prop::VIDEO_FORMAT, "video-format", Format::Str),
        (prop::HWDEC, "hwdec-current", Format::Str),
        (prop::SUB_VISIBLE, "sub-visibility", Format::Flag),
        (prop::EOF, "eof-reached", Format::Flag),
        (prop::AUDIO, "aid", Format::Str),
        (prop::AUDIO_PARAMS, "audio-params", Format::Str),
        (prop::AUDIO_BITRATE, "audio-bitrate", Format::Int),
        (prop::ROTATION, "video-out-params/rotate", Format::Int),
        (prop::MUTE, "mute", Format::Flag),
        (prop::SUB, "sid", Format::Str),
        (prop::TRACK_COUNT, "track-list/count", Format::Int),
        (prop::LOOP_FILE, "loop-file", Format::Str),
        (prop::AB_START, "ab-loop-a", Format::Str),
        (prop::AB_END, "ab-loop-b", Format::Str),
        (prop::SUB_DELAY, "sub-delay", Format::Double),
        (prop::CHAPTER, "chapter", Format::Int),
        (prop::CHAPTER_COUNT, "chapter-list/count", Format::Int),
        (prop::PAUSED_FOR_CACHE, "paused-for-cache", Format::Flag),
        (prop::CACHE_TIME, "demuxer-cache-time", Format::Double),
        (
            prop::SOURCE_ROTATION,
            "video-dec-params/rotate",
            Format::Int,
        ),
        (prop::AUDIO_DEVICES, "audio-device-list", Format::Str),
        (prop::SECONDARY_SUB, "secondary-sid", Format::Str),
        (
            prop::SECONDARY_SUB_VISIBLE,
            "secondary-sub-visibility",
            Format::Flag,
        ),
        (prop::AUDIO_DELAY, "audio-delay", Format::Double),
        (prop::SUB_POS, "sub-pos", Format::Int),
        (prop::SECONDARY_SUB_POS, "secondary-sub-pos", Format::Int),
        (prop::SEEKABLE, "seekable", Format::Flag),
        (prop::SUB_TEXT, "sub-text", Format::Str),
        (prop::SECONDARY_SUB_TEXT, "secondary-sub-text", Format::Str),
    ] {
        mpv.observe_property(id, name, format)?;
    }
    mpv.add_hook(HOOK_LOAD, "on_load")?;
    mpv.add_hook(HOOK_PRELOADED, "on_preloaded")?;
    Ok(Arc::new(mpv))
}

impl Session {
    fn effective_hwdec_str(&self) -> &'static str {
        self.machine
            .effective_hwdec_str(self.enhancements.monitor_lut.is_some())
    }

    pub(in crate::player) fn log_mpv_err<T>(
        context: &str,
        result: std::result::Result<T, iris_mpv::Error>,
    ) {
        if let Err(error) = result {
            log::debug!("mpv {context} ignored: {error}");
        }
    }

    pub fn set_hwdec(&mut self, hwdec: Hwdec) {
        self.machine.user_hwdec = hwdec;
        Self::log_mpv_err(
            "set hwdec",
            self.mpv
                .command_async(&["set", "hwdec", self.effective_hwdec_str()]),
        );
    }

    pub fn set_sub_lang(&mut self, sub_lang: SubLang) {
        Self::log_mpv_err(
            "set slang",
            self.mpv
                .command_async(&["set", "slang", sub_lang.mpv_slang()]),
        );
    }

    pub fn set_sub_scale(&mut self, scale: f64) {
        self.subtitle_scale = if scale.is_finite() {
            scale.clamp(MIN_SUB_SCALE, MAX_SUB_SCALE)
        } else {
            crate::settings::DEFAULT_SUB_SCALE
        };
        Self::log_mpv_err(
            "set sub-scale",
            self.mpv
                .set_property_f64_async("sub-scale", self.subtitle_scale),
        );
        Self::log_mpv_err(
            "set secondary-sub-scale",
            self.mpv
                .set_property_f64_async("secondary-sub-scale", self.subtitle_scale),
        );
    }

    /// Keeps the subtitle out of the picture while the host shows its text itself.
    pub fn withhold_subtitles(&mut self, withheld: bool) {
        let ops = self.machine.withhold_subtitles(withheld);
        if !ops.is_empty()
            && let Err(err) = self.run_ops(ops)
        {
            log::warn!("switching subtitle drawing failed: {err:#}");
        }
    }

    /// Re-apply subtitle geometry after a file load. mpv may restore an ASS or
    /// bitmap subtitle's file-local defaults after `loadfile`, which otherwise
    /// makes the same UI setting appear ineffective for some containers.
    pub(super) fn restore_subtitle_options_after_load(&mut self) {
        self.set_sub_scale(self.subtitle_scale);
        let _ = self.execute(Command::SetSubPos(self.machine.state.sub_pos));
        let _ = self.execute(Command::SetSecondarySubPos(
            self.machine.state.secondary_sub_pos,
        ));
        let _ = self.run_ops(vec![
            self.machine.sub_visibility_op(),
            self.machine.secondary_sub_visibility_op(),
        ]);
    }

    /// Re-applies the user's audio processing after a file transition. mpv may
    /// rebuild the per-file filter chain when `loadfile` promotes a new media
    /// entry, which otherwise makes a persisted EQ preset appear to reset until
    /// the user selects it again.
    pub(super) fn restore_audio_processing_after_load(&mut self) {
        let _ = self.execute(Command::SetAudioEqPreset(
            self.machine.state.audio_eq_preset,
        ));
    }

    pub fn set_on_eof_loop(&mut self, on_eof: OnEof) {
        self.machine.on_eof = on_eof;
        self.machine.state.loop_file = !self.machine.state.is_live && on_eof.is_loop_file();
        let loop_val = self.machine.loop_value(self.machine.state.is_live);
        Self::log_mpv_err(
            "set loop-file",
            self.mpv.command_async(&["set", "loop-file", loop_val]),
        );
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        self.set_hwdec(settings.hwdec);
        self.set_sub_lang(settings.sub_lang);
        self.set_sub_scale(settings.sub_scale);
        self.set_on_eof_loop(settings.on_eof);
        let _ = self.execute(Command::SetSubPos(settings.sub_pos));
        let _ = self.execute(Command::SetSecondarySubPos(settings.secondary_sub_pos));
        let _ = self.execute(Command::SetSubStyle {
            font: settings.sub_font.clone(),
            border_size: settings.sub_border_size,
            shadow_offset: settings.sub_shadow_offset,
            back_opacity: settings.sub_back_opacity,
            ass_override: settings.sub_ass_override,
        });
        let _ = self.execute(Command::SetDeinterlace(settings.deinterlace));
        let _ = self.execute(Command::SetAudioChannels(settings.audio_channels));
        let _ = self.execute(Command::SetAudioPassthrough(settings.audio_passthrough));
        let _ = self.execute(Command::SetAudioNormalizeDownmix(
            settings.audio_normalize_downmix,
        ));
        let _ = self.execute(Command::SetAudioDownmixLevels {
            center_db: settings.audio_center_mix_db,
            surround_db: settings.audio_surround_mix_db,
            lfe_downmix: settings.audio_lfe_downmix,
        });
        let _ = self.execute(Command::SetAudioGainDb(settings.audio_gain_db));
        let _ = self.execute(Command::SetAudioEqPreset(settings.audio_eq_preset));
        let _ = self.execute(Command::SetVideoEq {
            brightness: settings.video_eq_brightness,
            contrast: settings.video_eq_contrast,
            saturation: settings.video_eq_saturation,
            gamma: settings.video_eq_gamma,
        });
        let _ = self.execute(Command::SetVolumeBoost(settings.volume_boost));
        let _ = self.execute(Command::SetAudioPitchCorrection(
            settings.audio_pitch_correction,
        ));
        let dev = sanitize_audio_device(&settings.audio_device);
        Self::log_mpv_err(
            "set audio-device",
            self.mpv.command_async(&["set", "audio-device", &dev]),
        );
    }

    /// Re-applies the session's persistent video EQ after `loadfile` resets mpv's
    /// file-local colour properties. The machine keeps the values across media
    /// transitions, so this is the single restoration point for local, remote,
    /// and plugin-scoped loads.
    pub(super) fn restore_video_eq_after_load(&mut self) {
        let (brightness, contrast, saturation, gamma) = {
            let state = &self.machine.state;
            (
                state.eq_brightness,
                state.eq_contrast,
                state.eq_saturation,
                state.eq_gamma,
            )
        };
        let _ = self.execute(Command::SetVideoEq {
            brightness,
            contrast,
            saturation,
            gamma,
        });
    }

    pub(super) fn retire_active_lut(&mut self) {
        let Some(old) = self.enhancements.monitor_lut.take() else {
            return;
        };
        if matches!(self.kind(), Some(Kind::Video | Kind::Photo)) {
            Self::log_mpv_err(
                "reset hwdec",
                self.mpv
                    .command_async(&["set", "hwdec", self.effective_hwdec_str()]),
            );
        }
        match self.receipts.next().and_then(|receipt| {
            self.mpv
                .command_with_reply(receipt, &["set", "vf", ""])
                .map(|()| receipt)
                .map_err(anyhow::Error::from)
        }) {
            Ok(receipt) => self.enhancements.retired_luts.push((receipt, old)),
            Err(err) => {
                log::debug!("mpv tracked lut clear fallback: {err}");
                Self::log_mpv_err("reset vf", self.mpv.command_async(&["set", "vf", ""]));
                self.enhancements.loading_luts.push(old);
            }
        }
    }

    pub(super) fn reset_backend_for_load(&mut self) -> Result<()> {
        self.set_audio_analysis_mode(super::AudioAnalysisMode::Off);
        self.mpv.command_async(&["set", "ab-loop-b", "no"])?;
        self.mpv.command_async(&["set", "ab-loop-a", "no"])?;
        // A replacement must not reconfigure the outgoing photo's filters.
        self.set_mpv_transform(0., [0., 0.])?;
        Self::log_mpv_err(
            "reset video-rotate",
            self.mpv.command_async(&["set", "video-rotate", "0"]),
        );
        Self::log_mpv_err(
            "reset video-aspect-override",
            self.mpv
                .command_async(&["set", "video-aspect-override", "no"]),
        );
        Self::log_mpv_err(
            "reset panscan",
            self.mpv.set_property_f64_async("panscan", 0.),
        );
        Self::log_mpv_err(
            "reset sub-delay",
            self.mpv.set_property_f64_async("sub-delay", 0.),
        );
        Self::log_mpv_err(
            "reset secondary-sub-delay",
            self.mpv.set_property_f64_async("secondary-sub-delay", 0.),
        );
        Self::log_mpv_err(
            "reset secondary-sid",
            self.mpv.command_async(&["set", "secondary-sid", "no"]),
        );
        let _ = self.run_ops(vec![
            self.machine.sub_visibility_op(),
            self.machine.secondary_sub_visibility_op(),
        ]);
        Self::log_mpv_err(
            "reset audio-delay",
            self.mpv.set_property_f64_async("audio-delay", 0.),
        );
        Self::log_mpv_err("reset aid", self.mpv.command_async(&["set", "aid", "auto"]));
        Self::log_mpv_err("reset sid", self.mpv.command_async(&["set", "sid", "auto"]));
        Self::log_mpv_err(
            "reset hwdec",
            self.mpv
                .command_async(&["set", "hwdec", self.machine.user_hwdec.mpv_value()]),
        );
        if self.enhancements.monitor_lut.is_some() {
            self.retire_active_lut();
        } else {
            Self::log_mpv_err("reset vf", self.mpv.command_async(&["set", "vf", ""]));
        }
        Ok(())
    }

    pub fn transform(&mut self, zoom: f64, pan: [f64; 2]) -> Result<()> {
        if self.is_native_photo() {
            return Ok(());
        }
        let previous = self.visual.photo_resolution;
        let detail = zoom > 0.;
        if detail != matches!(previous, PhotoResolution::Detail)
            && self.kind() == Some(Kind::Photo)
            && let Some(edge) = self.machine.photo_meta().map(|photo| photo.mpv_fit_side())
            && edge < MAX_SIDE
        {
            let (w, h) = self.machine.state.video_size;
            let loaded = self.is_loaded();
            self.visual.photo_resolution = if detail {
                PhotoResolution::Detail
            } else if loaded && w.max(h) > i64::from(edge) {
                PhotoResolution::Refitting {
                    detail_edge: w.max(h),
                    zoom,
                    pan,
                }
            } else {
                PhotoResolution::Fit
            };
            if loaded && let Err(err) = self.apply_vf_filters() {
                self.visual.photo_resolution = previous;
                return Err(err);
            }
        }
        if let PhotoResolution::Refitting {
            zoom: target_zoom,
            pan: target_pan,
            ..
        } = &mut self.visual.photo_resolution
        {
            *target_zoom = zoom;
            *target_pan = pan;
            return Ok(());
        }
        self.set_mpv_transform(zoom, pan)?;
        Ok(())
    }

    /// Only complete output snapshots may update the published dimensions
    /// or finish a refit. Either axis alone can trigger the next snapshot.
    pub(super) fn apply_video_size(&mut self, size: Option<(i64, i64)>) {
        let Some((w, h)) = size else { return };
        self.machine.state.video_size = (w, h);
        if let PhotoResolution::Refitting {
            detail_edge,
            zoom,
            pan,
        } = &self.visual.photo_resolution
            && w.max(h) < *detail_edge
        {
            let zoom = *zoom;
            let pan = *pan;
            self.visual.photo_resolution = PhotoResolution::Fit;
            Self::log_mpv_err("fit photo", self.set_mpv_transform(zoom, pan));
        }
    }

    fn set_mpv_transform(&self, zoom: f64, pan: [f64; 2]) -> iris_mpv::Result<()> {
        self.mpv.set_property_f64_async("video-zoom", zoom)?;
        self.mpv.set_property_f64_async("video-pan-x", pan[0])?;
        self.mpv.set_property_f64_async("video-pan-y", pan[1])?;
        Ok(())
    }

    pub fn subtitle_inset(&mut self, logical_inset: f64, viewport_height: f64) {
        let offset =
            if logical_inset.is_finite() && viewport_height.is_finite() && viewport_height > 0. {
                let scaled = logical_inset * 720. / viewport_height;
                if scaled.is_finite() { scaled } else { 0. }
            } else {
                0.
            };
        if (offset - self.visual.subtitle_inset).abs() < 0.1 {
            return;
        }
        self.visual.subtitle_inset = offset;
        if let Err(e) =
            self.mpv
                .command_async(&["set", "sub-margin-y-offset", &offset.round().to_string()])
        {
            log::error!("subtitle safe area: {e}");
        }
    }

    /// Change presentation without treating the displayed photograph as a
    /// newly selected file. A failed native probe must leave mpv untouched.
    pub fn switch_photo_backend(&mut self, prepared: super::Prepared) -> Result<()> {
        if self.kind() != Some(Kind::Photo)
            || prepared.kind() != Some(Kind::Photo)
            || prepared.target().is_none()
            || prepared.target() != self.current()
            || self.is_native_photo() == prepared.native_photo()
            || self.enhancements.monitor_lut.is_some()
        {
            return Err(PlayerActionError::NoVisualMedia.into());
        }
        let private = self.machine.private_identity();
        let (h, v) = (self.machine.state.hflip, self.machine.state.vflip);
        let rotation = self.visual.extra_rotate;
        self.open(prepared, 0.)?;
        self.machine.set_private_identity(private);
        self.restore_user_orientation(h, v, rotation);
        Ok(())
    }

    // Photo filters are file-local. Loaded restores them after StartFile.
    fn restore_user_orientation(&mut self, h: bool, v: bool, rotate: u16) {
        self.machine.state.hflip = h;
        self.machine.state.vflip = v;
        self.visual.extra_rotate = rotate;
        if !self.is_native_photo() && !self.uses_filter_orientation() && rotate != 0 {
            let _ = self
                .mpv
                .command_async(&["set", "video-rotate", &rotate.to_string()]);
        }
    }

    fn uses_filter_orientation(&self) -> bool {
        self.machine
            .photo_meta()
            .is_some_and(crate::photo::Photo::uses_filter_orientation)
    }

    /// Clockwise rotation of source axes into the display axes.
    pub fn display_rotation(&self) -> u16 {
        let base = if let Some(photo) = self.machine.photo_meta() {
            let r = photo.display_rotation();
            if r != 0
                || photo.exif_orientation.is_some()
                || photo.mirror.is_some()
                || photo.size.is_some()
            {
                r
            } else {
                self.visual.source_rotation
            }
        } else {
            self.visual.source_rotation
        };
        (base + self.visual.extra_rotate) % 360
    }

    pub fn display_size(&self) -> (i64, i64) {
        let (w, h) = self.machine.state.video_size;
        // mpv reports the post-filter size. The texture ceiling on oversized
        // photos must not redefine 1:1. Still wait for this load's first frame.
        if w > 0
            && h > 0
            && let Some((width, height)) = self
                .machine
                .photo_meta()
                .and_then(|photo| photo.display_dimensions(self.visual.extra_rotate))
            && width > 0
            && height > 0
        {
            return (i64::from(width), i64::from(height));
        }
        // The HEIF format filter writes rotation metadata, leaving the frame axes unchanged.
        if self.display_axes_swapped() {
            (h, w)
        } else {
            (w, h)
        }
    }

    pub(super) fn display_axes_swapped(&self) -> bool {
        self.display_rotation() % 180 == 90
    }

    /// Returns user mirror flags in horizontal/vertical display order.
    pub fn display_flips(&self) -> (bool, bool) {
        let (hflip, vflip) = (self.machine.state.hflip, self.machine.state.vflip);
        if self.display_axes_swapped() {
            (vflip, hflip)
        } else {
            (hflip, vflip)
        }
    }

    /// Accepts only a background-validated data artifact, never a guest filter.
    /// This is a CPU preview transform; color-managed output is a separate stage.
    pub fn set_monitor_lut(&mut self, lut: Option<Arc<dyn MonitorLutFilter>>) -> Result<()> {
        if lut.is_some()
            && (self.is_native_photo()
                || !self.is_loaded()
                || !matches!(self.kind(), Some(Kind::Photo | Kind::Video)))
        {
            return Err(PlayerActionError::NoVisualMedia.into());
        }
        let previous = std::mem::replace(&mut self.enhancements.monitor_lut, lut);
        match self.apply_vf_filters_tracked(previous.is_some()) {
            Ok(Some(receipt)) => {
                if let Some(old) = previous {
                    self.enhancements.retired_luts.push((receipt, old));
                }
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(error) => {
                self.enhancements.monitor_lut = previous;
                let _ = self.apply_vf_filters();
                Err(error)
            }
        }
    }

    fn apply_vf_filters(&self) -> Result<()> {
        self.apply_vf_filters_tracked(false).map(|_| ())
    }

    pub(super) fn apply_restored_photo_vf_if_needed(&self) {
        if self.kind() == Some(Kind::Photo)
            && (matches!(self.visual.photo_resolution, PhotoResolution::Detail)
                || self.machine.state.hflip
                || self.machine.state.vflip
                || self.enhancements.monitor_lut.is_some()
                || (self.uses_filter_orientation() && self.visual.extra_rotate != 0))
        {
            let _ = self.apply_vf_filters();
        }
    }

    fn apply_vf_filters_tracked(&self, track_reply: bool) -> Result<Option<u64>> {
        if matches!(self.kind(), Some(Kind::Video | Kind::Photo)) {
            let _ = self
                .mpv
                .command_async(&["set", "hwdec", self.effective_hwdec_str()]);
        }
        let mut vf = if self.kind() == Some(Kind::Photo) {
            let filter_rot = self.uses_filter_orientation();
            let fallback = crate::photo::Photo::default();
            let meta = self.machine.photo_meta().unwrap_or(&fallback);
            meta.vf_chain_with_transforms(
                self.visual.extra_rotate,
                self.machine.state.hflip,
                self.machine.state.vflip,
                filter_rot,
                if matches!(self.visual.photo_resolution, PhotoResolution::Detail) {
                    MAX_SIDE
                } else {
                    meta.mpv_fit_side()
                },
            )
            .unwrap_or_default()
        } else {
            let mut chain = Vec::new();
            if self.machine.state.hflip {
                chain.push("hflip");
            }
            if self.machine.state.vflip {
                chain.push("vflip");
            }
            chain.join(",")
        };
        if let Some(lut) = &self.enhancements.monitor_lut {
            if !vf.is_empty() {
                vf.push(',');
            }
            vf.push_str(&lut.filter_spec()?);
        }
        if track_reply && let Ok(receipt) = self.receipts.next() {
            self.mpv.command_with_reply(receipt, &["set", "vf", &vf])?;
            return Ok(Some(receipt));
        }
        self.mpv.command_async(&["set", "vf", &vf])?;
        Ok(None)
    }

    pub fn recover_unloaded_after_gpu_reset(
        &mut self,
        settings: &Settings,
        zoom: f64,
        pan: [f64; 2],
    ) {
        if self.is_native_photo() {
            return;
        }
        if self.kind() != Some(Kind::Photo) {
            let has_path = self
                .mpv
                .get_property_string("path")
                .is_ok_and(|p| !p.is_empty());
            if has_path {
                if self.kind() == Some(Kind::Video)
                    && self
                        .mpv
                        .get_property_string("current-vo")
                        .map(|vo| vo.is_empty())
                        .unwrap_or(true)
                    && self
                        .mpv
                        .get_property_string("vid")
                        .map(|vid| vid.is_empty() || vid == "no")
                        .unwrap_or(true)
                {
                    Self::log_mpv_err(
                        "select first video track",
                        self.mpv.command_async(&["set", "vid", "1"]),
                    );
                }
                return;
            }
        }
        let taken_failed = match &mut self.machine.source {
            MediaSourceState::Failed { enhancements, .. } => Some(std::mem::take(enhancements)),
            _ => None,
        };
        let monitor_lut = self.enhancements.monitor_lut.clone().or_else(|| {
            taken_failed
                .as_ref()
                .and_then(|e| e.lut.as_ref())
                .and_then(std::sync::Weak::upgrade)
        });
        let pending_opening_timeline = match &self.machine.source {
            MediaSourceState::Opening {
                transport:
                    OpeningTransport::PluginScoped {
                        pending_chapters, ..
                    },
                ..
            } => pending_chapters.clone(),
            _ => None,
        };
        let saved_timeline = self
            .enhancements
            .timeline_owner
            .clone()
            .map(|owner| (owner, self.machine.state.chapters.clone()))
            .or_else(|| taken_failed.as_ref().and_then(|e| e.timeline.clone()))
            .or(pending_opening_timeline);
        let mut saved_plugin_tracks = self.enhancements.tracks.snapshot_wanted_live();
        if saved_plugin_tracks.is_empty()
            && let Some(failed) = &taken_failed
        {
            saved_plugin_tracks = failed
                .tracks
                .iter()
                .filter_map(std::sync::Weak::upgrade)
                .filter(|t| t.is_live())
                .collect();
        }
        let private_identity = self.machine.private_identity();
        let (
            pos,
            was_live,
            loop_file,
            ab_start,
            ab_end,
            hflip,
            vflip,
            extra_rotate,
            aspect,
            sub_delay,
            audio_delay,
        ) = match &self.machine.source {
            MediaSourceState::Failed { recovery, .. } => (
                recovery.time_pos,
                recovery.is_live,
                recovery.loop_file,
                recovery.ab_start,
                recovery.ab_end,
                recovery.hflip,
                recovery.vflip,
                recovery.extra_rotate,
                recovery.aspect,
                recovery.sub_delay,
                recovery.audio_delay,
            ),
            _ => (
                self.machine.state.time_pos,
                self.machine.state.is_live,
                self.machine.state.loop_file,
                self.machine.state.ab_start,
                self.machine.state.ab_end,
                self.machine.state.hflip,
                self.machine.state.vflip,
                self.visual.extra_rotate,
                self.machine.state.aspect,
                self.machine.state.sub_delay,
                self.machine.state.audio_delay,
            ),
        };
        let (paused, eof_paused) = (self.machine.state.paused, self.machine.eof_paused());
        enum ReloadSource {
            Local {
                path: std::path::PathBuf,
                kind: Option<Kind>,
                photo: Box<Option<crate::photo::Photo>>,
            },
            ArchiveStaged {
                uri: crate::media_uri::MediaUri,
                title: String,
                kind: Kind,
                staging: Arc<crate::archive::ArchiveStaging>,
            },
            Remote(Box<RemoteMediaRequest>),
            Scoped(Arc<ScopedPlayback>),
            None,
        }
        let reload_src = if let Some(path) = self.current().map(std::path::Path::to_path_buf) {
            ReloadSource::Local {
                path,
                kind: self.kind(),
                photo: Box::new(self.machine.photo_meta().cloned()),
            }
        } else {
            match &self.machine.source {
                MediaSourceState::Opening {
                    transport: OpeningTransport::ArchiveStaged { staging, .. },
                    ..
                }
                | MediaSourceState::Loaded {
                    transport: LoadedTransport::ArchiveStaged { staging },
                    ..
                } if staging.is_alive() => match (self.current_media_uri(), self.kind()) {
                    (Some(uri), Some(kind)) => ReloadSource::ArchiveStaged {
                        title: self
                            .current_title()
                            .map(str::to_owned)
                            .unwrap_or_else(|| uri.display_name()),
                        uri,
                        kind,
                        staging: Arc::clone(staging),
                    },
                    _ => ReloadSource::None,
                },
                MediaSourceState::Opening {
                    transport: OpeningTransport::DirectRemote { last_remote, .. },
                    ..
                }
                | MediaSourceState::Loaded {
                    transport: LoadedTransport::DirectRemote { last_remote, .. },
                    ..
                }
                | MediaSourceState::Failed {
                    transport: FailedTransport::StoppedRemote { last_remote },
                    ..
                } => ReloadSource::Remote(last_remote.clone()),
                state => match state.scoped_playback() {
                    Some(playback) => ReloadSource::Scoped(Arc::clone(playback)),
                    None => ReloadSource::None,
                },
            }
        };
        let saved_on_eof = self.machine.on_eof;
        let reload_on_eof = if !was_live && loop_file {
            OnEof::Loop
        } else if !was_live && !loop_file && settings.on_eof.is_loop_file() {
            OnEof::Pause
        } else {
            settings.on_eof
        };
        let mut reload_settings = settings.clone();
        reload_settings.on_eof = reload_on_eof;
        self.machine.on_eof = reload_on_eof;
        let reloaded = match reload_src {
            ReloadSource::Local { path, kind, photo } => {
                self.load(&path, kind, *photo, pos, false).is_ok()
            }
            ReloadSource::ArchiveStaged {
                uri,
                title,
                kind,
                staging,
            } => self
                .load_archive_staged(uri, title, kind, staging, pos, false)
                .is_ok(),
            ReloadSource::Remote(req) => {
                self.load_remote(*req, &reload_settings, pos, false).is_ok()
            }
            ReloadSource::Scoped(playback) => {
                if playback.stream.is_cancelled() {
                    self.discard_scoped();
                    false
                } else {
                    self.current_media_uri().is_some_and(|uri| {
                        self.reopen_scoped_after_gpu_reset(playback, uri, &reload_settings, pos)
                            .is_ok()
                    })
                }
            }
            ReloadSource::None => false,
        };
        self.machine.on_eof = saved_on_eof;
        if !reloaded {
            if let Some(failed) = taken_failed {
                self.machine.restore_failed_enhancements(failed);
            }
            return;
        }
        self.machine.set_private_identity(private_identity);
        self.restore_user_orientation(hflip, vflip, extra_rotate);
        self.enhancements.monitor_lut = monitor_lut;
        if let MediaSourceState::Opening {
            reattach_on_load, ..
        } = &mut self.machine.source
        {
            *reattach_on_load = saved_plugin_tracks;
        }
        if let Some((owner, chapters)) = saved_timeline {
            self.enhancements.timeline_owner = Some(owner);
            self.machine.state.chapters = chapters;
            self.update_plugin_chapter();
        }
        // For `Kind::Photo`, `loadfile_with_options` passes a file-local `vf` option;
        // defer restoring flips/rotation/LUT until `SessionEvent::Loaded` so file-local
        // `vf` applied at `StartFile` cannot clobber the restored filter chain.
        if self.kind() != Some(Kind::Photo)
            && (hflip || vflip || self.enhancements.monitor_lut.is_some())
        {
            let _ = self.apply_vf_filters();
        }
        if aspect != AspectMode::Original {
            let _ = self.execute(Command::SetAspect(aspect));
        }
        if sub_delay.abs() > 0.001 {
            let _ = self.execute(Command::SetSubDelay(sub_delay));
        }
        if audio_delay.abs() > 0.001 {
            let _ = self.execute(Command::SetAudioDelay(audio_delay));
        }
        if matches!(self.kind(), Some(Kind::Video | Kind::Audio)) {
            if let (Some(start), Some(end)) = (ab_start, ab_end)
                && !self.machine.state.is_live
                && start < end
            {
                Self::log_mpv_err(
                    "restore ab-loop-a",
                    self.mpv.set_property_f64_async("ab-loop-a", start),
                );
                Self::log_mpv_err(
                    "restore ab-loop-b",
                    self.mpv.set_property_f64_async("ab-loop-b", end),
                );
                Self::log_mpv_err(
                    "restore ab-loop-count",
                    self.mpv.command_async(&["set", "ab-loop-count", "inf"]),
                );
                self.machine.state.ab_start = Some(start);
                self.machine.state.ab_end = Some(end);
            }
            self.machine.state.paused = paused;
            self.machine.set_eof_paused(eof_paused);
            let _ = self
                .mpv
                .command_async(&["set", "pause", if paused { "yes" } else { "no" }]);
        }
        if zoom != 0. || pan != [0., 0.] {
            let _ = self.transform(zoom, pan);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use crate::library::Kind;
    use crate::player::machine::{MediaIdentity, OpeningTransport};
    use crate::player::{Command, MonitorLutFilter, Session, SubtitleSlot};

    #[test]
    fn photo_refit_tracks_the_latest_view_and_is_cancelled_on_replacement() {
        use crate::player::{PhotoResolution, SessionEvent};

        let mut session = Session::new_headless(true).unwrap();
        let from = (8000, 6000);
        session.machine.state.video_size = from;
        let pending = PhotoResolution::Refitting {
            detail_edge: from.0,
            zoom: 0.,
            pan: [0.; 2],
        };
        session.visual.photo_resolution = pending;
        session.transform(-0.5, [0.; 2]).unwrap();
        assert!(matches!(
            session.visual.photo_resolution,
            PhotoResolution::Refitting { zoom: -0.5, .. }
        ));
        session.apply(&SessionEvent::Reconfigured);
        // This idle backend has no output parameters. Even both axis
        // notifications cannot substitute for a complete snapshot.
        session.apply(&SessionEvent::Width(2364));
        assert!(matches!(
            session.visual.photo_resolution,
            PhotoResolution::Refitting { .. }
        ));
        session.apply(&SessionEvent::Height(0));
        session.apply(&SessionEvent::Width(2364));
        assert!(matches!(
            session.visual.photo_resolution,
            PhotoResolution::Refitting { .. }
        ));
        session.apply(&SessionEvent::Height(1774));
        assert_eq!(session.machine.state.video_size, from);
        assert!(matches!(
            session.visual.photo_resolution,
            PhotoResolution::Refitting { .. }
        ));
        session.apply_video_size(Some((2364, 1774)));
        assert_eq!(session.machine.state.video_size, (2364, 1774));
        assert!(matches!(
            session.visual.photo_resolution,
            PhotoResolution::Fit
        ));

        session.visual.photo_resolution = pending;
        session.prepare_enhancements_for_load();
        assert!(matches!(
            session.visual.photo_resolution,
            PhotoResolution::Fit
        ));

        session.machine.state.video_size = from;
        session.visual.photo_resolution = PhotoResolution::Refitting {
            detail_edge: from.0,
            zoom: -0.5,
            pan: [0.; 2],
        };
        session.apply_video_size(None);
        assert_eq!(session.machine.state.video_size, from);
        session.apply_video_size(Some((2364, 1774)));
        assert!(matches!(
            session.visual.photo_resolution,
            PhotoResolution::Fit
        ));
    }

    struct StubMonitorLut(PathBuf);

    impl MonitorLutFilter for StubMonitorLut {
        fn filter_spec(&self) -> anyhow::Result<String> {
            let path = self.0.to_str().expect("utf-8 test path");
            #[cfg(windows)]
            let owned = path.replace('\\', "/");
            #[cfg(windows)]
            let path = owned.as_str();
            let escape = |value: &str, special: &str| {
                let mut out = String::new();
                for ch in value.chars() {
                    if special.contains(ch) || ch.is_ascii_whitespace() {
                        out.push('\\');
                    }
                    out.push(ch);
                }
                out
            };
            let option = escape(path, ":\\'");
            let graph = format!(
                "lut3d=file={}:interp=trilinear",
                escape(&option, "[]=;,\\'")
            );
            Ok(format!(
                "@iris-monitor-lut:lavfi=graph=%{}%{}",
                graph.len(),
                graph
            ))
        }
    }

    #[test]
    fn monitor_lut_loads_through_native_filter_and_releases_on_stop() {
        let dir = crate::test_util::TestDir::new("lut-[,;' space");
        let cube_path = dir.join("preview.cube");
        std::fs::write(
            &cube_path,
            format!("LUT_3D_SIZE 2\n{}", "1 0 0\n".repeat(8)),
        )
        .unwrap();
        let lut: Arc<dyn MonitorLutFilter> = Arc::new(StubMonitorLut(cube_path));
        let mut session = Session::new_headless(true).unwrap();
        let video = format!(
            "memory://YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
            format!("FRAME\n{}", "x".repeat(384)).repeat(30)
        );
        let entry_id = session
            .mpv
            .loadfile_with_options(&video, "replace", &[("pause", "yes")])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.mpv.get_property_f64("time-pos").is_err() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        session.machine.begin_load(
            entry_id,
            MediaIdentity {
                local_path: None,
                uri: "memory://lut-test".into(),
                title: None,
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::Local,
            false,
        );
        let _ = session.machine.promote_opening_to_loaded();
        session.set_monitor_lut(Some(Arc::clone(&lut))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let filters = session.mpv.get_property_string("vf").unwrap();
            if filters.contains("iris-monitor-lut")
                && session
                    .mpv
                    .get_property_string("video-out-params/pixelformat")
                    .is_ok_and(|s| s.starts_with("rgb"))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "native LUT filter unavailable: {filters}, pixel format {:?}",
                session
                    .mpv
                    .get_property_string("video-out-params/pixelformat")
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(session.effective_hwdec_str(), "auto-copy");
        session.stop().unwrap();
        assert_eq!(session.effective_hwdec_str(), "auto-safe");
        session.shutdown();
    }

    #[test]
    fn subtitle_inset_rejects_non_finite_viewport_inputs() {
        let mut session = Session::new_headless(true).unwrap();
        session.subtitle_inset(f64::NAN, 900.);
        session.subtitle_inset(132., f64::INFINITY);
        session.subtitle_inset(f64::INFINITY, 900.);
        assert_eq!(session.visual.subtitle_inset, 0.);
        session.shutdown();
    }

    #[test]
    fn frame_and_subtitle_steps_confirm_real_landings_and_empty_cues() {
        use crate::player::{SeekStatus, TransportEffect};
        let dir = crate::test_util::TestDir::new("step-landing");
        let path = dir.join("steps.y4m");
        std::fs::write(
            &path,
            format!(
                "YUV4MPEG2 W2 H2 F10:1 Ip A1:1 C420jpeg\n{}",
                "FRAME\nxxxxxx".repeat(60)
            ),
        )
        .unwrap();
        std::fs::write(
            path.with_extension("srt"),
            concat!(
                "1\n00:00:01,000 --> 00:00:02,000\nFirst\n\n",
                "2\n00:00:04,000 --> 00:00:05,000\nSecond\n"
            ),
        )
        .unwrap();
        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&path, Some(Kind::Video), None, 1.1, true)
            .unwrap();
        let mut settle = |session: &mut Session, text: &str, target: f64| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(update) = events.try_recv() {
                    session.apply_update(&update);
                    session.flush_deferred();
                    let state = session.state();
                    if session.is_loaded()
                        && state.paused
                        && state.seek_status == SeekStatus::Settled
                        && state.current_sub_text.as_deref() == Some(text)
                    {
                        assert!((state.time_pos - target).abs() < 0.01, "{state:?}");
                        assert_eq!(session.mpv.get_property_string("pause").unwrap(), "yes");
                        return;
                    }
                } else {
                    thread::sleep(Duration::from_millis(2));
                }
                assert!(
                    Instant::now() < deadline,
                    "expected {text} at {target}s, got {:?}",
                    session.state()
                );
            }
        };
        settle(&mut session, "First", 1.1);
        session.execute(Command::SeekAbsolute(1.1)).unwrap();
        for step in [Command::SubSeekNext, Command::FrameBackStep] {
            assert_eq!(session.execute(step).unwrap(), TransportEffect::None);
        }
        settle(&mut session, "First", 1.1);
        for (command, cue, time) in [
            (Command::SubSeekPrev, "First", 1.1),
            (Command::FrameStep, "First", 1.2),
            (Command::FrameBackStep, "First", 1.1),
            (Command::SubSeekNext, "Second", 4.1),
            (Command::SubSeekNext, "Second", 4.1),
            (Command::SubSeekPrev, "First", 1.1),
        ] {
            assert_eq!(session.execute(command).unwrap(), TransportEffect::Step);
            assert!(session.state().seek_status.is_step());
            assert_eq!(
                session.execute(Command::SubSeekNext).unwrap(),
                TransportEffect::None
            );
            settle(&mut session, cue, time);
        }
        // Seeking takes over the position and preserves the pending pause.
        session.execute(Command::FrameStep).unwrap();
        session.execute(Command::SeekAbsolute(4.3)).unwrap();
        settle(&mut session, "Second", 4.3);
        // An explicit resume cancels mpv's pending automatic frame pause.
        session.execute(Command::FrameStep).unwrap();
        session.execute(Command::SetPaused(false)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            let state = session.state();
            if state.seek_status == SeekStatus::Settled && !state.paused && state.time_pos > 4.6 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "resume did not take over: {state:?}"
            );
            thread::sleep(Duration::from_millis(2));
        }
        // At EOF it must still be possible to go back to the previous frame.
        session.execute(Command::SeekAbsolute(5.9)).unwrap();
        for expected_end in [true, false] {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                while let Ok(update) = events.try_recv() {
                    session.apply_update(&update);
                }
                let state = session.state();
                if state.ended == expected_end
                    && state.paused
                    && state.seek_status == SeekStatus::Settled
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "EOF transition did not settle: {state:?}"
                );
                thread::sleep(Duration::from_millis(2));
            }
            if expected_end {
                assert_eq!(
                    session.execute(Command::FrameStep).unwrap(),
                    TransportEffect::None
                );
                assert_eq!(
                    session.execute(Command::FrameBackStep).unwrap(),
                    TransportEffect::Step
                );
            }
        }
        assert!(session.state().time_pos < 5.9);
        session.shutdown();
    }

    fn ebml_vint_size(n: usize) -> Vec<u8> {
        if n < 0x7f {
            vec![0x80 | (n as u8)]
        } else if n < 0x3fff {
            ((0x4000u16) | (n as u16)).to_be_bytes().to_vec()
        } else if n < 0x1f_ffff {
            vec![
                0x20 | ((n >> 16) as u8),
                ((n >> 8) & 0xff) as u8,
                (n & 0xff) as u8,
            ]
        } else {
            ((0x1000_0000u32) | (n as u32)).to_be_bytes().to_vec()
        }
    }

    fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(id.len() + 4 + payload.len());
        out.extend_from_slice(id);
        out.extend_from_slice(&ebml_vint_size(payload.len()));
        out.extend_from_slice(payload);
        out
    }

    fn ebml_uint(id: &[u8], val: u64) -> Vec<u8> {
        let bytes = val.to_be_bytes();
        let first_nz = bytes
            .iter()
            .position(|&b| b != 0)
            .unwrap_or(bytes.len() - 1);
        ebml_elem(id, &bytes[first_nz..])
    }

    fn ebml_f64(id: &[u8], val: f64) -> Vec<u8> {
        ebml_elem(id, &val.to_be_bytes())
    }

    fn ebml_str(id: &[u8], text: &str) -> Vec<u8> {
        ebml_elem(id, text.as_bytes())
    }

    /// Synthesizes a minimal valid Matroska (`.mkv`) file with a silent PCM audio
    /// track, a chapter, and two zlib-compressed (`ContentCompAlgo=0`) embedded
    /// subtitle tracks (`S_TEXT/UTF8` and `S_TEXT/ASS`).
    pub(super) fn build_zlib_subtitle_mkv(utf8_cue: &str, ass_cue: &str) -> Vec<u8> {
        chapter_fixture(utf8_cue, ass_cue, 1)
    }

    fn chapter_fixture(utf8_cue: &str, ass_cue: &str, count: u64) -> Vec<u8> {
        let mut ebml_body = Vec::new();
        ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x86], 1));
        ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0xF7], 1));
        ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0xF2], 4));
        ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0xF3], 8));
        ebml_body.extend_from_slice(&ebml_str(&[0x42, 0x82], "matroska"));
        ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x87], 4));
        ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x85], 2));
        let ebml = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_body);

        let mut info_body = Vec::new();
        info_body.extend_from_slice(&ebml_uint(&[0x2A, 0xD7, 0xB1], 1_000_000));
        info_body.extend_from_slice(&ebml_f64(&[0x44, 0x89], 4000.0));
        let info = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_body);

        let mut audio_spec = Vec::new();
        audio_spec.extend_from_slice(&ebml_f64(&[0xB5], 8000.0));
        audio_spec.extend_from_slice(&ebml_uint(&[0x9F], 1));
        audio_spec.extend_from_slice(&ebml_uint(&[0x62, 0x64], 16));
        let mut audio_track_body = Vec::new();
        audio_track_body.extend_from_slice(&ebml_uint(&[0xD7], 1));
        audio_track_body.extend_from_slice(&ebml_uint(&[0x73, 0xC5], 1));
        audio_track_body.extend_from_slice(&ebml_uint(&[0x83], 2));
        audio_track_body.extend_from_slice(&ebml_str(&[0x86], "A_PCM/INT/LIT"));
        audio_track_body.extend_from_slice(&ebml_elem(&[0xE1], &audio_spec));
        let audio_track = ebml_elem(&[0xAE], &audio_track_body);

        let zlib_encodings = ebml_elem(
            &[0x6D, 0x80],
            &ebml_elem(
                &[0x62, 0x40],
                &ebml_elem(&[0x50, 0x34], &ebml_uint(&[0x42, 0x54], 0)),
            ),
        );

        let mut utf8_sub_body = Vec::new();
        utf8_sub_body.extend_from_slice(&ebml_uint(&[0xD7], 2));
        utf8_sub_body.extend_from_slice(&ebml_uint(&[0x73, 0xC5], 2));
        utf8_sub_body.extend_from_slice(&ebml_uint(&[0x83], 17));
        utf8_sub_body.extend_from_slice(&ebml_uint(&[0x88], 1));
        utf8_sub_body.extend_from_slice(&ebml_str(&[0x22, 0xB5, 0x9C], "chi"));
        utf8_sub_body.extend_from_slice(&ebml_str(&[0x53, 0x6E], "Embedded Zlib UTF8"));
        utf8_sub_body.extend_from_slice(&ebml_str(&[0x86], "S_TEXT/UTF8"));
        utf8_sub_body.extend_from_slice(&zlib_encodings);
        let utf8_sub_track = ebml_elem(&[0xAE], &utf8_sub_body);

        let ass_header = concat!(
            "[Script Info]\nScriptType: v4.00+\nPlayResX: 1280\nPlayResY: 720\n\n",
            "[V4+ Styles]\n",
            "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, ",
            "Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, ",
            "Alignment, MarginL, MarginR, MarginV, Encoding\n",
            "Style: Default,sans-serif,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\n",
            "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
        );
        let mut ass_sub_body = Vec::new();
        ass_sub_body.extend_from_slice(&ebml_uint(&[0xD7], 3));
        ass_sub_body.extend_from_slice(&ebml_uint(&[0x73, 0xC5], 3));
        ass_sub_body.extend_from_slice(&ebml_uint(&[0x83], 17));
        ass_sub_body.extend_from_slice(&ebml_uint(&[0x88], 0));
        ass_sub_body.extend_from_slice(&ebml_str(&[0x22, 0xB5, 0x9C], "eng"));
        ass_sub_body.extend_from_slice(&ebml_str(&[0x53, 0x6E], "Embedded Zlib ASS"));
        ass_sub_body.extend_from_slice(&ebml_str(&[0x86], "S_TEXT/ASS"));
        ass_sub_body.extend_from_slice(&ebml_elem(&[0x63, 0xA2], ass_header.as_bytes()));
        ass_sub_body.extend_from_slice(&zlib_encodings);
        let ass_sub_track = ebml_elem(&[0xAE], &ass_sub_body);

        let mut tracks_body = Vec::new();
        tracks_body.extend_from_slice(&audio_track);
        tracks_body.extend_from_slice(&utf8_sub_track);
        tracks_body.extend_from_slice(&ass_sub_track);
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks_body);

        let mut atoms = Vec::new();
        for index in 0..count {
            let mut atom = ebml_uint(&[0x73, 0xC4], index + 1);
            atom.extend_from_slice(&ebml_uint(&[0x91], index * 1_000_000_000));
            atom.extend_from_slice(&ebml_elem(&[0x80], &ebml_str(&[0x85], "Opening")));
            atoms.extend_from_slice(&ebml_elem(&[0xB6], &atom));
        }
        let chapters = ebml_elem(&[0x10, 0x43, 0xA7, 0x70], &ebml_elem(&[0x45, 0xB9], &atoms));

        let simple_block = |track_num: u8, rel_ts: i16, data: &[u8]| {
            let mut payload = Vec::with_capacity(4 + data.len());
            payload.push(0x80 | track_num);
            payload.extend_from_slice(&rel_ts.to_be_bytes());
            payload.push(0x80);
            payload.extend_from_slice(data);
            ebml_elem(&[0xA3], &payload)
        };
        let block_group = |track_num: u8, rel_ts: i16, dur_ms: u64, data: &[u8]| {
            let mut block_payload = Vec::with_capacity(4 + data.len());
            block_payload.push(0x80 | track_num);
            block_payload.extend_from_slice(&rel_ts.to_be_bytes());
            block_payload.push(0x00);
            block_payload.extend_from_slice(data);
            let mut group = ebml_elem(&[0xA1], &block_payload);
            group.extend_from_slice(&ebml_uint(&[0x9B], dur_ms));
            ebml_elem(&[0xA0], &group)
        };

        let utf8_compressed = miniz_oxide::deflate::compress_to_vec_zlib(utf8_cue.as_bytes(), 6);
        let ass_line = format!("0,0,Default,,0,0,0,,{ass_cue}");
        let ass_compressed = miniz_oxide::deflate::compress_to_vec_zlib(ass_line.as_bytes(), 6);
        let silence = vec![0u8; 16_000];

        let mut cluster_body = Vec::new();
        cluster_body.extend_from_slice(&ebml_uint(&[0xE7], 0));
        cluster_body.extend_from_slice(&simple_block(1, 0, &silence));
        cluster_body.extend_from_slice(&block_group(2, 100, 3000, &utf8_compressed));
        cluster_body.extend_from_slice(&block_group(3, 100, 3000, &ass_compressed));
        cluster_body.extend_from_slice(&simple_block(1, 1000, &silence));
        cluster_body.extend_from_slice(&simple_block(1, 2000, &silence));
        cluster_body.extend_from_slice(&simple_block(1, 3000, &silence));
        let cluster = ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body);

        let mut segment_body = Vec::new();
        segment_body.extend_from_slice(&info);
        segment_body.extend_from_slice(&tracks);
        segment_body.extend_from_slice(&chapters);
        segment_body.extend_from_slice(&cluster);
        let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &segment_body);

        let mut out = ebml;
        out.extend_from_slice(&segment);
        out
    }

    #[test]
    fn mpv_config_zlib_detection_and_matroska_matching() {
        assert!(!super::mpv_config_has_zlib(
            "-Dgpl=false -Dlibmpv=true -Dauto_features=disabled -Dlcms2=enabled"
        ));
        assert!(super::mpv_config_has_zlib(
            "-Dgpl=false -Dlibmpv=true -Dzlib=enabled -Dauto_features=disabled"
        ));
        assert!(!super::mpv_config_has_zlib("-Dlibmpv=true -Dzlib=disabled"));
        assert!(super::mpv_config_has_zlib(
            "-Dlibmpv=true -Dprefix=/opt/homebrew/Cellar/mpv/0.40.0"
        ));

        for p in [
            "movie.mkv",
            "MOVIE.MKV",
            "audio.mka",
            "subs.mks",
            "stereo.mk3d",
            "clip.webm",
        ] {
            assert!(super::is_matroska_path(std::path::Path::new(p)), "{p}");
        }
        for p in ["movie.mp4", "clip.mov", "noext", "sub.srt"] {
            assert!(!super::is_matroska_path(std::path::Path::new(p)), "{p}");
        }

        let mkv_url = url::Url::parse("https://cdn.example.com/v1/episode.mkv?token=abc").unwrap();
        assert!(super::is_matroska_remote(&mkv_url, "Episode 01"));
        let opaque_url = url::Url::parse("https://cdn.example.com/stream/42").unwrap();
        assert!(super::is_matroska_remote(&opaque_url, "Episode 01.MKV"));
        assert!(!super::is_matroska_remote(&opaque_url, "Episode 01.mp4"));
    }

    #[test]
    fn consecutive_chapter_selections_keep_the_last_real_target_on_audio() {
        use crate::player::{SeekStatus, SessionEvent, TransportEffect};
        let dir = crate::test_util::TestDir::new("chapter-target");
        for count in [2, 3] {
            let path = dir.join(format!("chapters-{count}.mka"));
            std::fs::write(&path, chapter_fixture("one", "two", count)).unwrap();
            let mut session = Session::new_headless(true).unwrap();
            let mut events = session.events().unwrap();
            // Sources without an explicit kind default to video. Frame commands
            // must also check that a video output was actually negotiated.
            session
                .load(&path, Some(Kind::Video), None, 0., true)
                .unwrap();
            let mut settle = |session: &mut Session, target: i64| {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    while let Ok(update) = events.try_recv() {
                        session.apply_update(&update);
                    }
                    session.flush_deferred();
                    let state = session.state();
                    if session.is_loaded()
                        && state.paused
                        && state.chapters.len() as u64 == count
                        && state.current_chapter == target
                        && state.seek_status == SeekStatus::Settled
                        && state.chapter_target.is_none()
                        && (state.time_pos - target as f64).abs() < 0.01
                    {
                        break;
                    }
                    assert!(Instant::now() < deadline, "{state:?}");
                    thread::sleep(Duration::from_millis(2));
                }
            };
            settle(&mut session, 0);
            assert_eq!(
                session.execute(Command::FrameStep).unwrap(),
                TransportEffect::None
            );
            assert_eq!(
                session.execute(Command::NextChapter).unwrap(),
                TransportEffect::Seek
            );
            // Do not consume the first notification before the next key.
            assert_eq!(
                session.execute(Command::NextChapter).unwrap(),
                if count == 2 {
                    TransportEffect::None
                } else {
                    TransportEffect::Seek
                }
            );
            let last = count as i64 - 1;
            settle(&mut session, last);
            assert_eq!(
                session.execute(Command::NextChapter).unwrap(),
                TransportEffect::None
            );

            // mpv is paused on the last chapter and won't repeat its index.
            session.set_plugin_timeline("test".into(), &[]).unwrap();
            assert_eq!(session.state().current_chapter, -1);
            session.revoke_plugin_tracks("test");
            session.flush_deferred();
            assert_eq!(session.state().current_chapter, last);

            // Simulate an old index surviving a lost chapter notification.
            session.apply(&SessionEvent::Chapter(0));
            session.apply(&SessionEvent::QueueOverflow);
            session.flush_deferred();
            assert_eq!(session.state().current_chapter, last);
            assert_eq!(
                session.execute(Command::NextChapter).unwrap(),
                TransportEffect::None
            );
            session.shutdown();
        }
    }

    #[test]
    fn paused_same_position_seeks_confirm_even_when_mpv_coalesces_the_clock() {
        use crate::player::{SeekStatus, SessionEvent, TransportEffect};

        let dir = crate::test_util::TestDir::new("transport-replies");
        let path = dir.join("chapters.mkv");
        std::fs::write(&path, build_zlib_subtitle_mkv("First", "Second")).unwrap();
        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&path, Some(Kind::Video), None, 0., true)
            .unwrap();
        let mut settle = |session: &mut Session| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                while let Ok(update) = events.try_recv() {
                    session.apply_update(&update);
                }
                session.flush_deferred();
                let state = session.state();
                if session.is_loaded()
                    && state.paused
                    && state.current_chapter == 0
                    && !state.chapters.is_empty()
                    && state.seek_status == SeekStatus::Settled
                    && state.pause_receipt.is_none()
                {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "transport did not settle: {state:?}"
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        settle(&mut session);
        assert_eq!(session.state().chapters.len(), 1);
        for command in [Command::NextChapter, Command::SelectChapter(1)] {
            assert_eq!(session.execute(command).unwrap(), TransportEffect::None);
            assert_eq!(session.state().seek_status, SeekStatus::Settled);
        }
        session.apply(&SessionEvent::Seekable(false));
        assert!(session.execute(Command::SeekRelative(30.)).is_err());
        assert!(session.execute(Command::SubSeekNext).is_err());
        assert_eq!(session.state().seek_status, SeekStatus::Settled);
        session.apply(&SessionEvent::Seekable(true));
        // An empty subtitle step must block immediate handoff while queued,
        // but mustn't wait for a Seek event that will never arrive.
        session.execute(Command::SubSeekPrev).unwrap();
        assert!(matches!(
            session.state().seek_status,
            SeekStatus::Stepping(_)
        ));
        settle(&mut session);
        session.execute(Command::SetPaused(true)).unwrap();
        assert!(session.state().pause_receipt.is_some());
        for target in [1., 1., 2., 2.] {
            assert_eq!(
                session.execute(Command::SeekAbsolute(target)).unwrap(),
                TransportEffect::Seek
            );
            assert!(matches!(
                session.state().seek_status,
                SeekStatus::Submitted(_)
            ));
            settle(&mut session);
            assert!((session.state().time_pos - target).abs() < 0.01);
        }
        session.shutdown();
    }

    #[test]
    fn embedded_zlib_mkv_subtitles_load_and_decode_cues() {
        let dir = crate::test_util::TestDir::new("mkv-zlib-subs");
        let mkv_path = dir.join("sample.mkv");
        let utf8_cue = "你好世界 Embedded Zlib UTF8";
        let ass_cue = "测试ASS字幕 Embedded Zlib ASS";
        std::fs::write(&mkv_path, build_zlib_subtitle_mkv(utf8_cue, ass_cue)).unwrap();

        for force_lavf_fallback in [false, true] {
            let mut session = Session::new_headless(true).unwrap();
            if force_lavf_fallback {
                session.mpv_has_zlib = false;
            }
            let mut events = session.events().unwrap();
            session
                .load(&mkv_path, Some(Kind::Video), None, 0.5, true)
                .unwrap();

            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                while let Ok(update) = events.try_recv() {
                    session.apply_update(&update);
                }
                session.flush_deferred();
                let subs = session.tracks_of(crate::player::TrackKind::Sub);
                let text = session.mpv.get_property_string("sub-text").ok();
                if session.is_loaded() && subs.len() == 2 && text.as_deref() == Some(utf8_cue) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "force_lavf={force_lavf_fallback}: expected 2 embedded sub tracks and cue {utf8_cue:?}, got loaded={} tracks={subs:?} sub-text={text:?} demuxer={:?}",
                    session.is_loaded(),
                    session.mpv.get_property_string("current-demuxer")
                );
                thread::sleep(Duration::from_millis(10));
            }

            let subs = session.tracks_of(crate::player::TrackKind::Sub);
            assert!(subs.iter().all(|t| !t.external));
            assert_eq!(subs[0].title, "Embedded Zlib UTF8");
            assert_eq!(subs[0].lang, "chi");
            assert!(subs[0].selected);
            assert_eq!(subs[1].title, "Embedded Zlib ASS");
            assert_eq!(subs[1].lang, "eng");
            assert_eq!(session.state().chapters.len(), 1);
            assert_eq!(session.state().chapters[0].title, "Opening");
            if force_lavf_fallback || !session.mpv_has_zlib {
                assert_eq!(
                    session.mpv.get_property_string("current-demuxer").unwrap(),
                    "lavf"
                );
            }

            // Switch to the second zlib-compressed ASS track and verify cue text decodes.
            let ass_id = subs[1].id;
            session
                .execute(Command::SelectSubtitle(Some(ass_id)))
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                while let Ok(update) = events.try_recv() {
                    session.apply_update(&update);
                }
                session.flush_deferred();
                if session.mpv.get_property_string("sub-text").ok().as_deref() == Some(ass_cue) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "force_lavf={force_lavf_fallback}: expected ASS cue {ass_cue:?}, got {:?}",
                    session.mpv.get_property_string("sub-text")
                );
                thread::sleep(Duration::from_millis(10));
            }

            // Verify file-local demuxer=lavf does not leak to a subsequent non-Matroska load.
            let y4m_path = dir.join("clip.y4m");
            std::fs::write(
                &y4m_path,
                format!(
                    "YUV4MPEG2 W2 H2 F10:1 Ip A1:1 C420jpeg\n{}",
                    "FRAME\nxxxxxx".repeat(10)
                ),
            )
            .unwrap();
            session
                .load(&y4m_path, Some(Kind::Video), None, 0.0, true)
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !session.is_loaded() {
                while let Ok(update) = events.try_recv() {
                    session.apply_update(&update);
                }
                session.flush_deferred();
                assert!(Instant::now() < deadline, "non-Matroska reload timed out");
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(session.mpv.get_property_string("demuxer").unwrap(), "");
            session.shutdown();
        }
    }

    #[test]
    fn gpu_reset_recovery_preserves_failed_enhancements_on_error_and_photo_vf_on_load() {
        use std::collections::BTreeMap;

        use crate::media_uri::MediaUri;
        use crate::photo::Photo;
        use crate::player::machine::{FailedEnhancements, FailedTransport, MediaSourceState};
        use crate::player::{Chapter, ExternalTrack, RemoteMediaRequest};
        use crate::settings::Settings;

        struct StubTrack;
        impl ExternalTrack for StubTrack {
            fn owner(&self) -> &str {
                "plugin-a"
            }
            fn id(&self) -> &str {
                "sub-1"
            }
            fn label(&self) -> &str {
                "English"
            }
            fn lang(&self) -> Option<&str> {
                Some("en")
            }
            fn is_audio(&self) -> bool {
                false
            }
            fn url(&self) -> &str {
                "http://127.0.0.1:9/sub.vtt"
            }
            fn is_live(&self) -> bool {
                true
            }
        }

        // Part 1: Failed retry must restore `FailedEnhancements` instead of dropping them.
        let mut session = Session::new_headless(true).unwrap();
        let dir = crate::test_util::TestDir::new("gpu-reset-photo-vf");
        let lut: Arc<dyn MonitorLutFilter> = Arc::new(StubMonitorLut(dir.join("dummy.cube")));
        let track: Arc<dyn ExternalTrack> = Arc::new(StubTrack);
        session.machine.source = MediaSourceState::Failed {
            identity: MediaIdentity {
                local_path: None,
                uri: "http://[::1".into(),
                title: Some("Broken".into()),
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            transport: FailedTransport::StoppedRemote {
                last_remote: Box::new(RemoteMediaRequest {
                    uri: MediaUri::HttpUrl("http://[::1".into()),
                    playback_url: "http://[::1".into(),
                    title: "Broken".into(),
                    kind: Kind::Video,
                    headers: BTreeMap::new(),
                    subtitles: Vec::new(),
                    is_live: false,
                    photo: None,
                }),
            },
            enhancements: FailedEnhancements {
                lut: Some(Arc::downgrade(&lut)),
                tracks: vec![Arc::downgrade(&track)],
                timeline: Some((
                    "plugin-a".into(),
                    vec![Chapter {
                        title: "Ch1".into(),
                        time: 0.0,
                    }],
                )),
            },
            recovery: Default::default(),
        };
        session.recover_unloaded_after_gpu_reset(&Settings::default(), 0.0, [0.0, 0.0]);
        match &session.machine.source {
            MediaSourceState::Failed { enhancements, .. } => {
                assert!(
                    enhancements
                        .lut
                        .as_ref()
                        .and_then(|w| w.upgrade())
                        .is_some(),
                    "failed reload must preserve FailedEnhancements.lut"
                );
                assert_eq!(
                    enhancements.tracks.len(),
                    1,
                    "failed reload must preserve FailedEnhancements.tracks"
                );
                assert!(
                    enhancements.timeline.is_some(),
                    "failed reload must preserve FailedEnhancements.timeline"
                );
            }
            _ => panic!("expected session to remain in Failed state after failed retry"),
        }

        // Part 2: Kind::Photo with file-local `vf` from `photo.mpv_options()` must not clobber
        // restored user `hflip` after GPU-reset reload completes.
        let mut events = session.events().unwrap();
        let photo_path = dir.join("frame.y4m");
        std::fs::write(
            &photo_path,
            format!(
                "YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
                format!("FRAME\n{}", "x".repeat(384)).repeat(2)
            ),
        )
        .unwrap();
        let photo_meta = Photo {
            size: Some((16, 16)),
            rotate_cw: 90,
            filter_orientation: true,
            ..Default::default()
        };
        assert_eq!(photo_meta.vf_chain(0).as_deref(), Some("format=rotate=90"));
        session
            .load(&photo_path, Some(Kind::Photo), Some(photo_meta), 0.0, true)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.is_loaded() {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            assert!(Instant::now() < deadline, "initial photo load timed out");
            thread::sleep(Duration::from_millis(5));
        }

        // Apply user display horizontal flip (source vflip because rotate_cw=90 swaps axes),
        // simulate GPU-reset stop, then recover.
        session.execute(Command::ToggleHFlip).unwrap();
        assert!(session.state().vflip);
        assert_eq!(session.display_flips(), (true, false));
        session.mpv.command(&["stop"]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while session
            .mpv
            .get_property_string("path")
            .is_ok_and(|p| !p.is_empty())
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        session.recover_unloaded_after_gpu_reset(&Settings::default(), 0.0, [0.0, 0.0]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.is_loaded() {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            assert!(Instant::now() < deadline, "recovered photo load timed out");
            thread::sleep(Duration::from_millis(5));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let vf = session.mpv.get_property_string("vf").unwrap_or_default();
            if vf.contains("vflip") && vf.contains("rotate=90") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "restored photo vf was clobbered: got {vf:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
        session.shutdown();
    }

    #[test]
    fn local_media_enables_in_memory_readahead_without_clobbering_photos_or_network_streams() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::media_uri::MediaUri;
        use crate::player::{ScopedPlayback, ScopedStream};
        use crate::settings::Settings;

        struct StubScopedStream {
            url: String,
            stopped: AtomicBool,
        }

        impl ScopedStream for StubScopedStream {
            fn root_url(&self) -> anyhow::Result<String> {
                Ok(self.url.clone())
            }
            fn is_cancelled(&self) -> bool {
                self.stopped.load(Ordering::Acquire)
            }
            fn advance_seek(&self) -> anyhow::Result<()> {
                Ok(())
            }
            fn stop(&self) {
                self.stopped.store(true, Ordering::Release);
            }
        }

        let dir = crate::test_util::TestDir::new("local-readahead-cache");
        let y4m_body = format!(
            "YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
            format!("FRAME\n{}", "x".repeat(384)).repeat(10)
        );
        let video_path = dir.join("clip.y4m");
        let audio_path = dir.join("track.mkv");
        let photo_path = dir.join("still.y4m");
        std::fs::write(&video_path, &y4m_body).unwrap();
        std::fs::write(&audio_path, build_zlib_subtitle_mkv("hi", "hi")).unwrap();
        std::fs::write(&photo_path, &y4m_body).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let server_done = Arc::new(AtomicBool::new(false));
        let done_flag = Arc::clone(&server_done);
        let server_bytes = y4m_body.into_bytes();
        let server_thread = thread::spawn(move || {
            while !done_flag.load(Ordering::Acquire) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = socket.set_nonblocking(false);
                let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req = Vec::new();
                let mut byte = [0u8; 1];
                while !req.ends_with(b"\r\n\r\n") && req.len() < 8192 {
                    if socket.read_exact(&mut byte).is_err() {
                        break;
                    }
                    req.push(byte[0]);
                }
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    server_bytes.len()
                );
                let _ = socket.write_all(&server_bytes);
            }
        });

        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        let wait_loaded = |session: &mut Session,
                           events: &mut futures::channel::mpsc::UnboundedReceiver<
            crate::player::SessionUpdate,
        >,
                           label: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !session.is_loaded() {
                while let Ok(update) = events.try_recv() {
                    session.apply_update(&update);
                }
                session.flush_deferred();
                assert!(Instant::now() < deadline, "{label} load timed out");
                thread::sleep(Duration::from_millis(10));
            }
        };

        // Baseline defaults before any load: disk cache is globally disabled, `cache=auto`.
        let default_cache = session.mpv.get_property_string("cache").unwrap();
        let default_max_bytes = session
            .mpv
            .get_property_string("demuxer-max-bytes")
            .unwrap();
        let default_readahead = session
            .mpv
            .get_property_f64("demuxer-readahead-secs")
            .unwrap();
        assert_eq!(default_cache, "auto");
        assert_eq!(
            session.mpv.get_property_string("cache-on-disk").unwrap(),
            "no"
        );
        let expected_local_max_bytes = (32u64 * 1024 * 1024).to_string();
        assert_ne!(default_max_bytes, expected_local_max_bytes);
        assert!((default_readahead - 20.0).abs() > 1.0);

        // 1. Local video enables in-memory 32MiB / 20s read-ahead cache (`cache-on-disk=no`).
        session
            .load(&video_path, Some(Kind::Video), None, 0.0, true)
            .unwrap();
        wait_loaded(&mut session, &mut events, "local video");
        assert_eq!(session.mpv.get_property_string("cache").unwrap(), "yes");
        assert_eq!(
            session.mpv.get_property_string("cache-on-disk").unwrap(),
            "no"
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("demuxer-max-bytes")
                .unwrap(),
            expected_local_max_bytes
        );
        assert!(
            (session
                .mpv
                .get_property_f64("demuxer-readahead-secs")
                .unwrap()
                - 20.0)
                .abs()
                < 0.01
        );

        // 2. Local audio enables the exact same in-memory read-ahead cache.
        session
            .load(&audio_path, Some(Kind::Audio), None, 0.0, true)
            .unwrap();
        wait_loaded(&mut session, &mut events, "local audio");
        assert_eq!(session.mpv.get_property_string("cache").unwrap(), "yes");
        assert_eq!(
            session.mpv.get_property_string("cache-on-disk").unwrap(),
            "no"
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("demuxer-max-bytes")
                .unwrap(),
            expected_local_max_bytes
        );
        assert!(
            (session
                .mpv
                .get_property_f64("demuxer-readahead-secs")
                .unwrap()
                - 20.0)
                .abs()
                < 0.01
        );

        // 3. Switching to a local photo restores baseline cache defaults (no read-ahead leak).
        session
            .load(&photo_path, Some(Kind::Photo), None, 0.0, true)
            .unwrap();
        wait_loaded(&mut session, &mut events, "local photo");
        assert_eq!(
            session.mpv.get_property_string("cache").unwrap(),
            default_cache
        );
        assert_eq!(
            session.mpv.get_property_string("cache-on-disk").unwrap(),
            "no"
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("demuxer-max-bytes")
                .unwrap(),
            default_max_bytes
        );
        assert!(
            (session
                .mpv
                .get_property_f64("demuxer-readahead-secs")
                .unwrap()
                - default_readahead)
                .abs()
                < 0.01
        );

        // 4. Local video -> WebDAV / plugin scoped network stream restores mpv's network cache
        //    defaults without leaking or downgrading `demuxer-max-bytes` / `demuxer-readahead-secs`.
        session
            .load(&video_path, Some(Kind::Video), None, 0.0, true)
            .unwrap();
        wait_loaded(&mut session, &mut events, "local video before scoped");
        assert_eq!(session.mpv.get_property_string("cache").unwrap(), "yes");

        let scoped_url = format!("http://{addr}/clip.y4m");
        let stream = Arc::new(StubScopedStream {
            url: scoped_url.clone(),
            stopped: AtomicBool::new(false),
        });
        let playback = Arc::new(ScopedPlayback {
            url: scoped_url,
            profile: None,
            kind: Kind::Video,
            title: "WebDAV Clip".into(),
            is_live: false,
            photo: None,
            attachments: Vec::new(),
            chapters: None,
            stream,
        });
        session
            .open_scoped(
                playback,
                MediaUri::Plugin {
                    plugin_id: "iris.webdav".into(),
                    source_id: "nas".into(),
                    entry_id: "/clip.y4m".into(),
                },
                &Settings::default(),
                Default::default(),
            )
            .unwrap();
        wait_loaded(&mut session, &mut events, "scoped webdav stream");
        assert_eq!(
            session.mpv.get_property_string("cache").unwrap(),
            default_cache
        );
        assert_eq!(
            session.mpv.get_property_string("cache-on-disk").unwrap(),
            "no"
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("demuxer-max-bytes")
                .unwrap(),
            default_max_bytes
        );
        assert!(
            (session
                .mpv
                .get_property_f64("demuxer-readahead-secs")
                .unwrap()
                - default_readahead)
                .abs()
                < 0.01
        );

        session.shutdown();
        server_done.store(true, Ordering::Release);
        let _ = server_thread.join();
    }

    fn silent_wav(channels: u16) -> Vec<u8> {
        // 3 seconds of silent 8kHz 16-bit PCM WAV.
        let sample_rate: u32 = 8_000;
        let stride = channels * 2;
        let data_bytes = sample_rate * u32::from(stride) * 3;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * u32::from(stride)).to_le_bytes()); // byte rate
        wav.extend_from_slice(&stride.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        wav.resize(44 + data_bytes as usize, 0);
        wav
    }

    #[test]
    fn a_delayed_pause_observation_cannot_override_a_replacement_entry() {
        use crate::player::SessionEvent;

        let dir = crate::test_util::TestDir::new("pause-handoff");
        let path = dir.join("song.wav");
        std::fs::write(&path, silent_wav(1)).unwrap();
        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        let mut receive = || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(update) = events.try_recv() {
                    return update;
                }
                assert!(Instant::now() < deadline, "expected player update");
                thread::sleep(Duration::from_millis(2));
            }
        };
        session
            .load(&path, Some(Kind::Audio), None, 0., true)
            .unwrap();
        while !session.is_loaded() {
            session.apply_update(&receive());
        }
        let old_entry = session.machine.source.entry_id().unwrap();
        session.execute(Command::SetPaused(false)).unwrap();
        let delayed = loop {
            let update = receive();
            if matches!(update.event, SessionEvent::Paused(false)) {
                break update;
            }
            session.apply_update(&update);
        };

        // A paused handoff sets the global property before replacing the entry.
        session.mpv.set_property_string("pause", "yes").unwrap();
        session
            .load(&path, Some(Kind::Audio), None, 0., true)
            .unwrap();
        let new_entry = session.machine.source.entry_id().unwrap();
        assert_ne!(old_entry, new_entry);
        assert_eq!(delayed.playlist_entry_id, Some(old_entry));
        session.apply_update(&delayed);
        assert!(session.state().paused);
        session.apply_update(&crate::player::SessionUpdate {
            playlist_entry_id: None,
            event: SessionEvent::Paused(false),
        });
        assert!(session.state().paused);
        let mut confirmed = false;
        while !session.is_loaded() {
            let update = receive();
            confirmed |= update.playlist_entry_id == Some(new_entry)
                && matches!(update.event, SessionEvent::Paused(true));
            session.apply_update(&update);
        }
        assert!(confirmed && session.state().paused);
        session.shutdown();
    }

    #[test]
    fn buffering_suspends_analysis_and_track_commands_revoke_before_aid_arrives() {
        use crate::player::{AudioAnalysisMode, SessionEvent};

        let dir = crate::test_util::TestDir::new("audio-commands");
        let path = dir.join("song.wav");
        std::fs::write(&path, silent_wav(1)).unwrap();
        let mut session = Session::new_headless(false).unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&path, Some(Kind::Audio), None, 0., true)
            .unwrap();
        let mode = AudioAnalysisMode::Levels;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.is_loaded()
            || session.state().audio != "1"
            || !session.state().audio_parameters.supports_analysis(mode)
        {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            assert!(Instant::now() < deadline, "decoder not ready");
            thread::sleep(Duration::from_millis(5));
        }
        session.set_audio_analysis_mode(mode);
        assert!(session.machine.audio_filter.is_some());
        session.apply(&SessionEvent::Buffering(true));
        assert!(session.machine.audio_filter.is_none());
        assert!(session.audio_analysis_frame().is_none());
        session.apply(&SessionEvent::Buffering(false));
        assert!(session.machine.audio_filter.is_some());

        // Do not deliver any aid changes after dispatch; mpv may coalesce
        // the entire round trip. Selecting the already-active track is inert.
        for command in [Command::SelectAudio(None), Command::NextAudio] {
            session.set_audio_analysis_mode(mode);
            let revision = session.state().audio_track_revision;
            session.execute(Command::SelectAudio(Some(1))).unwrap();
            assert_eq!(session.analysis_mode, mode);
            session.execute(command).unwrap();
            session.execute(Command::SelectAudio(Some(1))).unwrap();
            assert_ne!(session.state().audio_track_revision, revision);
            assert_eq!(session.analysis_mode, AudioAnalysisMode::Off);
            assert!(session.machine.audio_filter.is_none());
        }
        session.shutdown();
    }

    #[test]
    fn default_settings_downmix_six_channels_to_stereo() {
        let dir = crate::test_util::TestDir::new("audio-downmix");
        let path = dir.join("surround.wav");
        std::fs::write(&path, silent_wav(6)).unwrap();
        let mut session = Session::new_headless(true).unwrap();
        session.apply_settings(&crate::settings::Settings::default());
        session
            .load(&path, Some(Kind::Audio), None, 0., true)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(layout) = session.mpv.get_property_string("audio-out-params/channels") {
                assert_eq!(layout, "stereo");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "audio output was not initialized"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn audio_sidecar_and_manual_subtitles_decode_live_sub_text() {
        let dir = crate::test_util::TestDir::new("audio-subtitles");
        let audio_path = dir.join("song.wav");
        let auto_srt = dir.join("song.srt");
        let manual_srt = dir.join("manual.srt");
        let secondary_srt = dir.join("secondary.srt");

        std::fs::write(&audio_path, silent_wav(1)).unwrap();

        let auto_cue = "你好音频自动字幕";
        let manual_cue = "手动加载音频字幕";
        std::fs::write(
            &auto_srt,
            format!("1\n00:00:00,000 --> 00:00:03,000\n{auto_cue}\n"),
        )
        .unwrap();
        std::fs::write(
            &manual_srt,
            format!("1\n00:00:00,000 --> 00:00:03,000\n{manual_cue}\n"),
        )
        .unwrap();
        let secondary_cue = "顶部副字幕";
        std::fs::write(
            &secondary_srt,
            format!("1\n00:00:00,000 --> 00:00:03,000\n{secondary_cue}\n"),
        )
        .unwrap();

        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&audio_path, Some(Kind::Audio), None, 0.5, true)
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            session.flush_deferred();
            if session.is_loaded()
                && session.state().current_sub_text.as_deref() == Some(auto_cue)
                && !session.tracks_of(crate::player::TrackKind::Sub).is_empty()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected auto-loaded audio subtitle {auto_cue:?}, got loaded={} tracks={:?} current_sub_text={:?}",
                session.is_loaded(),
                session.tracks_of(crate::player::TrackKind::Sub),
                session.state().current_sub_text
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(session.state().subs_visible);

        // Manually load a second external subtitle onto the playing audio track.
        session
            .execute(Command::LoadSubtitle {
                path: manual_srt,
                slot: SubtitleSlot::Primary,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            session.flush_deferred();
            if session.state().current_sub_text.as_deref() == Some(manual_cue) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected manually loaded audio subtitle {manual_cue:?}, got tracks={:?} current_sub_text={:?}",
                session.tracks_of(crate::player::TrackKind::Sub),
                session.state().current_sub_text
            );
            thread::sleep(Duration::from_millis(10));
        }

        // A secondary-slot external subtitle must not take over the primary `sid` or sub-text.
        session
            .execute(Command::LoadSubtitle {
                path: secondary_srt,
                slot: SubtitleSlot::Secondary,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            session.flush_deferred();
            let secondary_id = session.state().secondary_sub.parse::<i64>().ok();
            let tracks = session.tracks_of(crate::player::TrackKind::Sub);
            let secondary_track = tracks.iter().find(|track| {
                track
                    .external_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with("secondary.srt"))
            });
            let primary_still_manual = tracks.iter().any(|track| {
                track.selected
                    && track
                        .external_path
                        .as_deref()
                        .is_some_and(|path| path.ends_with("manual.srt"))
            });
            if secondary_id.is_some()
                && secondary_id == secondary_track.map(|track| track.id)
                && primary_still_manual
                && session.state().secondary_sub_text.as_deref() == Some(secondary_cue)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected secondary subtitle to be assigned without disturbing primary selection, got tracks={:?} secondary_sub={:?}",
                tracks,
                session.state().secondary_sub,
            );
            thread::sleep(Duration::from_millis(10));
        }

        // Toggling subtitle visibility updates state immediately so the audio card can hide cues.
        session.execute(Command::SetSubVisibility(false)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            session.flush_deferred();
            if !session.state().subs_visible {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected subs_visible=false after SetSubVisibility(false)"
            );
            thread::sleep(Duration::from_millis(10));
        }

        session.shutdown();
    }

    #[test]
    fn legacy_ass_without_script_info_loads_from_a_staged_copy() {
        let dir = crate::test_util::TestDir::new("legacy-ass-subtitle");
        let audio_path = dir.join("legacy.wav");
        let subtitle_path = dir.join("legacy.ass");
        std::fs::write(&audio_path, silent_wav(1)).unwrap();
        let cue = "缺少段头的旧字幕";
        let subtitle = format!(
            "\u{feff}[V4+ Styles]\r\n\
             Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\r\n\
             Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\r\n\
             \r\n\
             [Events]\r\n\
             Format: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n\
             Dialogue: Marked=0,0:00:00.00,0:00:03.00,Default,,0000,0000,0000,,{cue}\r\n"
        );
        std::fs::write(&subtitle_path, &subtitle).unwrap();

        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&audio_path, Some(Kind::Audio), None, 0.5, true)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            session.flush_deferred();
            if session.is_loaded() {
                break;
            }
            assert!(Instant::now() < deadline, "audio load timed out");
            thread::sleep(Duration::from_millis(10));
        }

        session
            .execute(Command::LoadSubtitle {
                path: subtitle_path.clone(),
                slot: SubtitleSlot::Primary,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            session.flush_deferred();
            if session.state().current_sub_text.as_deref() == Some(cue) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected the cue from the headerless ASS, got {:?}",
                session.state().current_sub_text
            );
            thread::sleep(Duration::from_millis(10));
        }
        let subtitles = session.tracks_of(crate::player::TrackKind::Sub);
        assert_eq!(subtitles.len(), 1);
        let external_path = subtitles[0]
            .external_path
            .as_deref()
            .expect("the staged subtitle path should be visible in the track list");
        assert_ne!(external_path, subtitle_path.to_str().unwrap());
        assert!(external_path.contains("iris-subtitle-repair-"));
        assert_eq!(std::fs::read(&subtitle_path).unwrap(), subtitle.as_bytes());

        let unreadable = dir.join("unreadable.ass");
        std::fs::write(&unreadable, "not an SSA subtitle\r\n").unwrap();
        let error = session
            .execute(Command::LoadSubtitle {
                path: unreadable,
                slot: SubtitleSlot::Primary,
            })
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<crate::player::PlayerActionError>(),
            Some(&crate::player::PlayerActionError::SubtitleLoadFailed)
        );
        assert!(format!("{error:#}").contains("mpv error"));
        session.shutdown();
    }

    #[test]
    fn apply_settings_pushes_independent_primary_and_secondary_sub_positions() {
        let mut session = Session::new_headless(true).unwrap();
        let settings = crate::settings::Settings {
            sub_pos: 70,
            secondary_sub_pos: 18,
            ..crate::settings::Settings::default()
        };
        session.apply_settings(&settings);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let primary = session.mpv.get_property_f64("sub-pos").ok();
            let secondary = session.mpv.get_property_f64("secondary-sub-pos").ok();
            if primary.is_some_and(|value| (value - 70.).abs() < 0.5)
                && secondary.is_some_and(|value| (value - 18.).abs() < 0.5)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected sub-pos=70 and secondary-sub-pos=18, got primary={primary:?} secondary={secondary:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
        session.shutdown();
    }

    #[test]
    fn demuxer_cache_time_observes_absolute_endpoint_and_resets_cleanly_on_reload_and_overflow() {
        use crate::player::SessionEvent;

        let dir = crate::test_util::TestDir::new("demuxer-cache-time");
        let audio_path = dir.join("song.wav");
        let photo_path = dir.join("still.y4m");
        std::fs::write(&audio_path, silent_wav(1)).unwrap();
        std::fs::write(
            &photo_path,
            format!(
                "YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\nFRAME\n{}",
                "x".repeat(384)
            ),
        )
        .unwrap();

        let mut session = Session::new_headless(false).unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&audio_path, Some(Kind::Audio), None, 0.0, true)
            .unwrap();
        assert_eq!(session.state().cache_end, None);

        let mut observed_cache_ends = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            while let Ok(update) = events.try_recv() {
                if let Some(SessionEvent::CacheEnd(Some(end))) = session.apply_update(&update) {
                    observed_cache_ends.push(*end);
                }
            }
            session.flush_deferred();
            if session.is_loaded()
                && session.state().duration > 0.
                && session.state().cache_end.is_some_and(|v| v > 0.)
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        assert!(session.is_loaded(), "audio load timed out");
        let dur = session.state().duration;
        assert!(dur > 2.0, "expected ~3s wav duration, got {dur}");
        let end = session
            .state()
            .cache_end
            .expect("expected demuxer-cache-time to populate cache_end on cached local audio");
        assert!(
            end.is_finite() && end > 0. && end <= dur + 0.5,
            "unexpected demuxer-cache-time={end} for duration={dur}"
        );
        // Observe playback briefly to verify absolute `demuxer-cache-time` never jitters backward.
        let sample_until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < sample_until {
            while let Ok(update) = events.try_recv() {
                if let Some(SessionEvent::CacheEnd(Some(v))) = session.apply_update(&update) {
                    observed_cache_ends.push(*v);
                }
            }
            session.flush_deferred();
            thread::sleep(Duration::from_millis(10));
        }
        for pair in observed_cache_ends.windows(2) {
            assert!(
                pair[1] + 1e-6 >= pair[0],
                "demuxer-cache-time moved backwards during steady playback: {observed_cache_ends:?}"
            );
        }

        // QueueOverflow resync must refresh `cache_end` directly from `demuxer-cache-time`.
        session.machine.state.cache_end = None;
        session.apply(&SessionEvent::QueueOverflow);
        assert!(
            session.state().cache_end.is_some_and(|v| v > 0.),
            "QueueOverflow resync must repopulate cache_end from demuxer-cache-time"
        );

        // Switching to a local photo (cache=auto -> no cache) resets `cache_end` cleanly to None.
        session
            .load(&photo_path, Some(Kind::Photo), None, 0.0, true)
            .unwrap();
        assert_eq!(session.state().cache_end, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.is_loaded() {
            while let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            }
            session.flush_deferred();
            assert!(Instant::now() < deadline, "photo load timed out");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(session.state().cache_end, None);

        session.shutdown();
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_mpv_session_pins_hwdec_threads_to_one() {
        let mpv = super::create_headless(true).expect("headless mpv");
        assert_eq!(
            mpv.get_property_string("hwdec-threads").ok().as_deref(),
            Some("1")
        );
    }
}
