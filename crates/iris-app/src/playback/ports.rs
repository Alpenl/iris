//! Headless playback session port and UI-decoupled domain change DTOs.
//!
//! Intentionally free of window/chrome visibility flags (`fullscreen`, `chrome_visible`,
//! `sidebar_visible`, `settings_open`, `palette_open`, `popover_open`) and free of GPUI
//! repaint policies (those live exclusively in `crates/iris/src/ui/views.rs`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::player::{
    AspectMode, Chapter, Command, ExternalTrack, MediaStats, MonitorLutFilter,
    PlaybackSnapshotInput, PlaybackState, PlayerActionError, ScopedPlayback, Session, SessionEvent,
    SessionUpdate, Track, TrackKind, coalesce_updates,
};
use iris_core::settings::{Hwdec, OnEof, Settings, SubLang};

/// Persistable playback position snapshot extracted from [`SessionPort`].
#[derive(Clone, Debug, PartialEq)]
pub enum PlayerProgress {
    Local {
        path: PathBuf,
        pos: f64,
        dur: f64,
        eof: bool,
    },
    Uri {
        uri: String,
        pos: f64,
        dur: f64,
        eof: bool,
    },
}

/// Localized user-facing error description for player commands (`PlayerActionError` and fallbacks).
pub fn player_action_error_label(err: &anyhow::Error) -> &'static str {
    if let Some(action) = err.downcast_ref::<PlayerActionError>() {
        return match action {
            PlayerActionError::NotSeekable => "当前媒体不支持设置 A-B 循环",
            PlayerActionError::InvalidAbRange => "A-B 循环区间无效或超出时长范围",
            PlayerActionError::NoVisualMedia => "LUT 预览仅适用于已加载的视频或图片",
            PlayerActionError::InvalidSubtitlePath => "本地字幕不支持远程或内部协议路径",
            PlayerActionError::SubtitleFileNotFound => "字幕文件不存在或不可读取",
            PlayerActionError::NonUnicodePath => "文件路径含有无法识别的字符，无法交给播放器",
        };
    }
    "当前状态无法执行此操作"
}

/// Unified headless session port over [`Session`], shared by [`super::PlaybackOrchestrator`],
/// [`crate::plugins::PluginController`], [`crate::catalog::CatalogController`], and [`crate::AppModel`].
///
/// Implemented once by [`Session`] in production and integration tests, and by deterministic
/// in-memory doubles in headless unit tests without invoking `mpv_create`.
pub trait SessionPort {
    type Update;

    fn state(&self) -> &PlaybackState;
    fn current(&self) -> Option<&Path>;
    fn current_media_uri(&self) -> Option<MediaUri>;
    fn current_title(&self) -> Option<&str>;
    fn may_share_current_identity(&self) -> bool;
    fn execute(&mut self, command: Command) -> Result<()>;

    fn coalesce_updates(batch: Vec<Self::Update>) -> Vec<Self::Update> {
        batch
    }
    fn kind(&self) -> Option<Kind> {
        None
    }
    fn current_uri(&self) -> Option<&str> {
        None
    }
    fn display_size(&self) -> (i64, i64) {
        (0, 0)
    }
    fn display_rotation(&self) -> u16 {
        0
    }
    fn display_flips(&self) -> (bool, bool) {
        (false, false)
    }
    fn tracks_of(&self, _kind: TrackKind) -> Vec<&Track> {
        Vec::new()
    }
    fn selected_track(&self, _kind: TrackKind) -> Option<&Track> {
        None
    }
    fn media_stats(&self) -> MediaStats {
        MediaStats::default()
    }
    fn refresh_dynamic_stats(&self, _stats: &mut MediaStats) {}
    fn apply_update<'a>(&mut self, _update: &'a Self::Update) -> Option<&'a SessionEvent> {
        None
    }
    fn flush_deferred(&mut self) {}
    fn set_hwdec(&mut self, _hwdec: Hwdec) {}
    fn set_sub_lang(&mut self, _sub_lang: SubLang) {}
    fn set_sub_scale(&mut self, _scale: f64) {}
    fn set_on_eof_loop(&mut self, _on_eof: OnEof) {}
    fn apply_settings(&mut self, _settings: &Settings) {}
    fn transform(&mut self, _zoom: f64, _pan: [f64; 2]) -> Result<()> {
        Ok(())
    }
    fn subtitle_inset(&mut self, _logical_inset: f64, _viewport_height: f64) {}
    fn recover_unloaded_after_gpu_reset(
        &mut self,
        _settings: &Settings,
        _zoom: f64,
        _pan: [f64; 2],
    ) {
    }
    fn shutdown(&self) {}

    fn has_scoped_stream(&self) -> bool {
        false
    }
    fn playback_snapshot_input(&self) -> PlaybackSnapshotInput {
        let st = self.state();
        PlaybackSnapshotInput {
            kind: self.kind(),
            media_uri: self.current_media_uri(),
            local_file_name: self
                .current()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned()),
            current_title: self.current_title().map(str::to_owned),
            private_identity: !self.may_share_current_identity(),
            position: st.time_pos,
            duration: st.duration,
            paused: st.paused,
            volume: st.volume,
            muted: st.muted,
            speed: st.speed,
            current_chapter: st.current_chapter,
            is_live: st.is_live,
            buffering: st.buffering,
        }
    }
    fn progress(&self) -> Option<PlayerProgress> {
        None
    }
    fn open_scoped(
        &mut self,
        _scoped: Arc<ScopedPlayback>,
        _uri: MediaUri,
        _settings: &Settings,
        _resume: f64,
    ) -> Result<()> {
        Ok(())
    }
    fn set_private_identity(&mut self, _private: bool) {}
    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
    fn release_scoped(&mut self) {}
    fn set_plugin_timeline(&mut self, _owner: String, _chapters: &[Chapter]) -> Result<()> {
        Ok(())
    }
    fn attach_plugin_track(&mut self, _track: Arc<dyn ExternalTrack>) -> Result<()> {
        Ok(())
    }
    fn revoke_plugin_tracks(&mut self, _owner: &str) {}
    fn set_monitor_lut(&mut self, _filter: Option<Arc<dyn MonitorLutFilter>>) -> Result<()> {
        Ok(())
    }
}

impl SessionPort for Session {
    type Update = SessionUpdate;

    fn coalesce_updates(batch: Vec<SessionUpdate>) -> Vec<SessionUpdate> {
        coalesce_updates(batch)
    }

    fn state(&self) -> &PlaybackState {
        Session::state(self)
    }

    fn kind(&self) -> Option<Kind> {
        Session::kind(self)
    }

    fn current(&self) -> Option<&Path> {
        Session::current(self)
    }

    fn current_uri(&self) -> Option<&str> {
        Session::current_uri(self)
    }

    fn current_media_uri(&self) -> Option<MediaUri> {
        Session::current_media_uri(self)
    }

    fn current_title(&self) -> Option<&str> {
        Session::current_title(self)
    }

    fn may_share_current_identity(&self) -> bool {
        Session::may_share_current_identity(self)
    }

    fn display_size(&self) -> (i64, i64) {
        Session::display_size(self)
    }

    fn display_rotation(&self) -> u16 {
        Session::display_rotation(self)
    }

    fn display_flips(&self) -> (bool, bool) {
        Session::display_flips(self)
    }

    fn tracks_of(&self, kind: TrackKind) -> Vec<&Track> {
        Session::tracks_of(self, kind)
    }

    fn selected_track(&self, kind: TrackKind) -> Option<&Track> {
        Session::selected_track(self, kind)
    }

    fn media_stats(&self) -> MediaStats {
        Session::media_stats(self)
    }

    fn refresh_dynamic_stats(&self, stats: &mut MediaStats) {
        Session::refresh_dynamic_stats(self, stats);
    }

    fn apply_update<'a>(&mut self, update: &'a SessionUpdate) -> Option<&'a SessionEvent> {
        Session::apply_update(self, update)
    }

    fn flush_deferred(&mut self) {
        Session::flush_deferred(self);
    }

    fn execute(&mut self, command: Command) -> Result<()> {
        Session::execute(self, command)
    }

    fn set_hwdec(&mut self, hwdec: Hwdec) {
        Session::set_hwdec(self, hwdec);
    }

    fn set_sub_lang(&mut self, sub_lang: SubLang) {
        Session::set_sub_lang(self, sub_lang);
    }

    fn set_sub_scale(&mut self, scale: f64) {
        Session::set_sub_scale(self, scale);
    }

    fn set_on_eof_loop(&mut self, on_eof: OnEof) {
        Session::set_on_eof_loop(self, on_eof);
    }

    fn apply_settings(&mut self, settings: &Settings) {
        Session::apply_settings(self, settings);
    }

    fn transform(&mut self, zoom: f64, pan: [f64; 2]) -> Result<()> {
        Session::transform(self, zoom, pan)
    }

    fn subtitle_inset(&mut self, logical_inset: f64, viewport_height: f64) {
        Session::subtitle_inset(self, logical_inset, viewport_height);
    }

    fn recover_unloaded_after_gpu_reset(&mut self, settings: &Settings, zoom: f64, pan: [f64; 2]) {
        Session::recover_unloaded_after_gpu_reset(self, settings, zoom, pan);
    }

    fn shutdown(&self) {
        Session::shutdown(self);
    }

    fn has_scoped_stream(&self) -> bool {
        Session::scoped_stream(self).is_some()
    }

    fn playback_snapshot_input(&self) -> PlaybackSnapshotInput {
        Session::playback_snapshot_input(self)
    }

    fn progress(&self) -> Option<PlayerProgress> {
        if let Some((path, pos, dur, eof)) = Session::progress(self) {
            Some(PlayerProgress::Local {
                path: path.to_path_buf(),
                pos,
                dur,
                eof,
            })
        } else {
            Session::uri_progress(self).map(|(uri, pos, dur, eof)| PlayerProgress::Uri {
                uri: uri.to_owned(),
                pos,
                dur,
                eof,
            })
        }
    }

    fn open_scoped(
        &mut self,
        scoped: Arc<ScopedPlayback>,
        uri: MediaUri,
        settings: &Settings,
        resume: f64,
    ) -> Result<()> {
        Session::open_scoped(self, scoped, uri, settings, resume)
    }

    fn set_private_identity(&mut self, private: bool) {
        Session::set_private_identity(self, private);
    }

    fn stop(&mut self) -> Result<()> {
        Session::stop(self)
    }

    fn release_scoped(&mut self) {
        Session::release_scoped(self);
    }

    fn set_plugin_timeline(&mut self, owner: String, chapters: &[Chapter]) -> Result<()> {
        Session::set_plugin_timeline(self, owner, chapters)
    }

    fn attach_plugin_track(&mut self, track: Arc<dyn ExternalTrack>) -> Result<()> {
        Session::attach_plugin_track(self, track)
    }

    fn revoke_plugin_tracks(&mut self, owner: &str) {
        Session::revoke_plugin_tracks(self, owner);
    }

    fn set_monitor_lut(&mut self, filter: Option<Arc<dyn MonitorLutFilter>>) -> Result<()> {
        Session::set_monitor_lut(self, filter)
    }
}

/// Pure semantic playback domain changes produced by [`super::PlaybackOrchestrator`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaybackDomainChanges {
    pub media_kind: Option<Kind>,
    pub loaded_or_reconfigured: bool,
    pub ended_settled: bool,
    pub buffering_changed: bool,
    pub duration_changed: bool,
    pub pause_or_speed_changed: bool,
    pub seeked: bool,
    pub audio_track_changed: bool,
    pub subtitle_track_changed: bool,
    pub volume_changed: bool,
    pub error_surfaced: bool,
    pub audio_devices_changed: bool,
    pub other_session_changed: bool,
}

impl PlaybackDomainChanges {
    /// Returns true when track/speed/duration/load state changed in a way that affects an open transport popover.
    pub const fn affects_transport_popover(&self) -> bool {
        self.audio_track_changed
            || self.audio_devices_changed
            || self.subtitle_track_changed
            || self.pause_or_speed_changed
            || self.duration_changed
            || self.loaded_or_reconfigured
    }
}

/// EOF transition decision emitted when playback newly reaches `Ended(true)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EofOutcome {
    #[default]
    None,
    SaveAndStepNext,
    SaveAndSettle,
}

/// Target metadata for the OS Now Playing / System Media Transport Controls bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NowPlayingSnapshot {
    pub title: String,
    pub is_video: bool,
}

/// Structured report produced from a coalesced batch of [`SessionUpdate`]s.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackEventReport {
    pub changes: PlaybackDomainChanges,
    pub position: Option<f64>,
    pub cache_duration_changed: bool,
    pub duration: f64,
    pub paused: bool,
    pub ended: bool,
    pub cache_end: Option<f64>,
    pub clock_changed: bool,
    pub should_flush_subtitles: bool,
    pub sleep_prevent_active: bool,
    /// `Some(Some(info))` updates OS Now Playing, `Some(None)` clears it, `None` keeps prior state (throttled).
    pub now_playing_updated: Option<Option<NowPlayingSnapshot>>,
    pub eof_outcome: EofOutcome,
    pub osd_messages: Vec<String>,
    pub error_code: Option<i32>,
}

/// Result of a user-initiated playback or visual-transform command.
#[derive(Debug, Default)]
pub struct PlaybackActionOutcome {
    pub osd: Option<String>,
    pub error: Option<anyhow::Error>,
    pub reset_image_view: bool,
    pub flip_pan_axis: Option<usize>,
}

/// Normalized hardware/system media key input routed into [`super::PlaybackOrchestrator`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaKeyInput {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    Seek(f64),
}

/// Action taken by [`super::PlaybackOrchestrator::handle_media_key`].
#[derive(Debug)]
pub enum MediaKeyOutcome {
    Ignored,
    Executed,
    StepQueue { delta: isize },
    Failed(anyhow::Error),
}

/// Outcome of flushing deferred external subtitle files for the active media generation.
#[derive(Debug)]
pub enum SubtitleFlushOutcome {
    Empty,
    MediaNotReady,
    Loaded {
        count: usize,
    },
    PartialFailure {
        count: usize,
        failed: usize,
        last_error: anyhow::Error,
    },
}

/// One channel of mpv's four-channel video equalizer (`Command::SetVideoEq`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqChannel {
    Brightness,
    Contrast,
    Saturation,
    Gamma,
}

impl EqChannel {
    pub const ALL: [EqChannel; 4] = [
        EqChannel::Brightness,
        EqChannel::Contrast,
        EqChannel::Saturation,
        EqChannel::Gamma,
    ];

    /// Localized label shared by the EQ stepper rows and the OSD.
    pub fn label(self) -> &'static str {
        match self {
            EqChannel::Brightness => "亮度",
            EqChannel::Contrast => "对比度",
            EqChannel::Saturation => "饱和度",
            EqChannel::Gamma => "伽马",
        }
    }

    pub fn value(self, state: &PlaybackState) -> i64 {
        match self {
            EqChannel::Brightness => state.eq_brightness,
            EqChannel::Contrast => state.eq_contrast,
            EqChannel::Saturation => state.eq_saturation,
            EqChannel::Gamma => state.eq_gamma,
        }
    }
}

/// Localized display label for an [`AspectMode`].
pub fn aspect_label(mode: AspectMode) -> &'static str {
    match mode {
        AspectMode::Original => "原始比例",
        AspectMode::Ratio16x9 => "16:9",
        AspectMode::Ratio4x3 => "4:3",
        AspectMode::Ratio21x9 => "21:9",
        AspectMode::FillCrop => "铺满裁剪",
    }
}

/// Localized display label for an audio or subtitle [`Track`].
pub fn track_label(track: &Track) -> String {
    let mut parts = Vec::new();
    if !track.title.is_empty() {
        parts.push(track.title.clone());
    }
    if !track.lang.is_empty()
        && !track
            .title
            .to_ascii_lowercase()
            .contains(&track.lang.to_ascii_lowercase())
    {
        parts.push(track.lang.clone());
    }
    if !track.codec.is_empty() {
        parts.push(track.codec.to_ascii_uppercase());
    }
    if parts.is_empty() {
        parts.push(format!("轨道 {}", track.id));
    }
    let mut text = parts.join(" · ");
    if track.external {
        text.push_str(" [外挂]");
    }
    text
}
