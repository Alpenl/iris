//! Headless playback session port and UI-decoupled domain change DTOs.
//!
//! Intentionally free of window/chrome visibility flags (`fullscreen`, `chrome_visible`,
//! `sidebar_visible`, `settings_open`, `palette_open`, `popover_open`) and free of GPUI
//! repaint policies (those live exclusively in `crates/iris/src/ui/views.rs`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::ownership::ControlledStateKey;
use iris_core::photo::PhotoBackground;
use iris_core::player::{
    AudioAnalysisFrame, AudioAnalysisMode, Chapter, Command, ExternalTrack, MediaStats,
    MonitorLutFilter, PlaybackSnapshotInput, PlaybackState, ScopedPlayback, ScreenshotCompletion,
    Session, SessionEvent, SessionUpdate, Track, TrackKind, TransportEffect, coalesce_updates,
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
        uri: MediaUri,
        pos: f64,
        dur: f64,
        eof: bool,
    },
}

impl PlayerProgress {
    pub(crate) fn remember(self, store: &mut iris_core::store::Store) -> bool {
        match self {
            Self::Local {
                path,
                pos,
                dur,
                eof,
            } => store.remember_path(&path, pos, dur, eof),
            Self::Uri { uri, pos, dur, eof } => store.remember(&uri, pos, dur, eof),
        }
    }
}

/// Unified headless session port over [`Session`], shared by [`super::PlaybackOrchestrator`],
/// [`crate::plugins::PluginController`], [`crate::catalog::CatalogController`], and [`crate::AppModel`].
///
/// Implemented once by [`Session`] in production and integration tests, and by deterministic
/// in-memory doubles in headless unit tests without invoking `mpv_create`.
pub trait SessionPort {
    type Update;

    fn state(&self) -> &PlaybackState;
    fn is_loaded(&self) -> bool;
    fn set_audio_analysis_mode(&mut self, _mode: AudioAnalysisMode) {}
    fn audio_analysis_frame(&self) -> Option<AudioAnalysisFrame> {
        None
    }
    fn seekable(&self) -> Option<bool> {
        None
    }
    fn current(&self) -> Option<&Path>;
    fn current_media_uri(&self) -> Option<MediaUri>;
    fn current_title(&self) -> Option<&str>;
    fn may_share_current_identity(&self) -> bool;
    fn execute(&mut self, command: Command) -> Result<TransportEffect>;

    fn request_screenshot(&mut self, path: PathBuf, with_subs: bool) -> Result<u64> {
        self.execute(Command::Screenshot { path, with_subs })?;
        Ok(0)
    }
    fn take_completed_screenshots(&mut self) -> Vec<ScreenshotCompletion> {
        Vec::new()
    }

    fn coalesce_updates(batch: Vec<Self::Update>) -> Vec<Self::Update> {
        batch
    }
    fn kind(&self) -> Option<Kind> {
        None
    }
    fn is_failed(&self) -> bool {
        false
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
    fn tracks_of(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.state()
            .tracks
            .iter()
            .filter(move |track| track.kind == kind)
    }
    /// Native choices can extend past the bounded menu and subtitle export list.
    fn available_tracks(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.tracks_of(kind)
    }
    fn selected_track(&self, kind: TrackKind) -> Option<&Track> {
        self.available_tracks(kind).find(|track| track.selected)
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
    fn withhold_subtitles(&mut self, _withheld: bool) {}
    fn set_on_eof_loop(&mut self, _on_eof: OnEof) {}
    fn set_initial_photo_background(&mut self, _background: PhotoBackground) {}
    fn set_photo_background(&mut self, _background: PhotoBackground) -> Result<()> {
        Ok(())
    }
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
            tracks: st.tracks.clone(),
            video_size: st.video_size,
            hwdec: st.hwdec.clone(),
            subs_visible: st.subs_visible,
            sub_delay: st.sub_delay,
            ab_start: st.ab_start,
            ab_end: st.ab_end,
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
        _start: iris_core::player::ScopedStart,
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

    fn set_audio_analysis_mode(&mut self, mode: AudioAnalysisMode) {
        Session::set_audio_analysis_mode(self, mode);
    }

    fn audio_analysis_frame(&self) -> Option<AudioAnalysisFrame> {
        Session::audio_analysis_frame(self)
    }

    fn state(&self) -> &PlaybackState {
        Session::state(self)
    }

    fn seekable(&self) -> Option<bool> {
        Session::seekable(self)
    }

    fn is_loaded(&self) -> bool {
        Session::is_loaded(self)
    }

    fn kind(&self) -> Option<Kind> {
        Session::kind(self)
    }

    fn is_failed(&self) -> bool {
        Session::is_failed(self)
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

    fn available_tracks(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        Session::available_tracks(self, kind)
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

    fn execute(&mut self, command: Command) -> Result<TransportEffect> {
        Session::execute(self, command)
    }

    fn request_screenshot(&mut self, path: PathBuf, with_subs: bool) -> Result<u64> {
        Session::request_screenshot(self, path, with_subs)
    }

    fn take_completed_screenshots(&mut self) -> Vec<ScreenshotCompletion> {
        Session::take_completed_screenshots(self)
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

    fn withhold_subtitles(&mut self, withheld: bool) {
        Session::withhold_subtitles(self, withheld);
    }

    fn set_on_eof_loop(&mut self, on_eof: OnEof) {
        Session::set_on_eof_loop(self, on_eof);
    }

    fn set_initial_photo_background(&mut self, background: PhotoBackground) {
        Session::set_initial_photo_background(self, background);
    }

    fn set_photo_background(&mut self, background: PhotoBackground) -> Result<()> {
        Session::set_photo_background(self, background)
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
                uri: MediaUri::parse(uri),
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
        start: iris_core::player::ScopedStart,
    ) -> Result<()> {
        Session::open_scoped(self, scoped, uri, settings, start)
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
    pub loaded: bool,
    pub ended_settled: bool,
    pub buffering_changed: bool,
    pub duration_changed: bool,
    pub pause_or_speed_changed: bool,
    /// Backend seek barrier. Advance the seek generation immediately.
    pub seeked: bool,
    /// First confirmed position after the latest seek, possibly in a later batch.
    pub seek_settled: bool,
    pub audio_track_changed: bool,
    pub subtitle_track_changed: bool,
    pub sub_text_changed: bool,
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

    /// Returns true when any non-position playback field changed and should trigger a deduped
    /// plugin `StateChanged` snapshot diff.
    pub const fn affects_plugin_state(&self) -> bool {
        self.loaded_or_reconfigured
            || self.ended_settled
            || self.buffering_changed
            || self.duration_changed
            || self.pause_or_speed_changed
            || self.seeked
            || self.audio_track_changed
            || self.subtitle_track_changed
            || self.volume_changed
            || self.other_session_changed
    }
}

/// EOF transition decision emitted when playback newly reaches `Ended(true)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EofOutcome {
    #[default]
    None,
    SaveAndStepNext {
        wrap: bool,
        shuffle: bool,
    },
    SaveAndSettle,
}

/// Target metadata for the OS Now Playing / System Media Transport Controls bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NowPlayingSnapshot {
    pub title: String,
    pub is_video: bool,
}

/// Completed mpv `screenshot-to-file` command paired with whether clipboard copy was requested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedScreenshot {
    pub id: u64,
    pub path: PathBuf,
    pub copy_to_clipboard: bool,
    pub error: Option<i32>,
}

/// Structured report produced from a coalesced batch of [`SessionUpdate`]s.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackEventReport {
    pub changes: PlaybackDomainChanges,
    /// This batch confirmed a new catalog item, including its history and source selection.
    pub media_open_confirmed: bool,
    pub position: Option<f64>,
    /// The playback clock moved during normal play, even if the batch ended paused.
    pub advanced_while_playing: bool,
    pub cache_duration_changed: bool,
    pub duration: f64,
    pub paused: bool,
    pub ended: bool,
    pub cache_end: Option<f64>,
    pub clock_changed: bool,
    /// Edge-triggered (`!was_actively_playing && now_actively_playing`) for timed (`Video` /
    /// `Audio`) playback, suppressed while a media load is pending or this window yielded.
    pub became_actively_playing: bool,
    /// Event-driven `records.tsv` persistence trigger (`true` on pause transition or
    /// post-seek position settlement when not scrubbing, loading, or at EOF).
    pub should_flush_progress: bool,
    pub should_flush_subtitles: bool,
    pub sleep_prevent_active: bool,
    /// `Some(Some(info))` updates OS Now Playing, `Some(None)` clears it, `None` keeps prior state (throttled).
    pub now_playing_updated: Option<Option<NowPlayingSnapshot>>,
    pub eof_outcome: EofOutcome,
    pub osd_messages: Vec<String>,
    pub completed_screenshots: Vec<CompletedScreenshot>,
    pub error_code: Option<i32>,
    /// Resolved `(lang, title)` when a user-initiated `cycle_subtitle_track` settles on a track.
    pub cycled_subtitle_track: Option<(String, String)>,
    /// `true` when handling this event batch updated remembered global settings
    /// (for example, syncing `sub_lang` from a cycled subtitle track) and sibling
    /// windows should receive a `WorkbenchSyncSnapshot`.
    pub workbench_synced: bool,
}

/// Result of a user-initiated playback or visual-transform command.
#[derive(Debug, Default)]
pub struct PlaybackActionOutcome {
    /// Successful transport dispatch, distinct from a no-op or a rejected action.
    pub(crate) repositioned: bool,
    pub osd: Option<String>,
    pub error: Option<anyhow::Error>,
    pub reset_image_view: bool,
    pub flip_pan_axis: Option<usize>,
    /// `true` when this action explicitly resumed timed (`Video` / `Audio`) playback.
    pub claimed_playback: bool,
}

/// Normalized hardware/system media key input routed through `AppModel::handle_media_key`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaKeyInput {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    Seek(f64),
}

/// Action taken by `AppModel::handle_media_key`.
#[derive(Debug)]
pub enum MediaKeyOutcome {
    Ignored,
    Executed { claimed_playback: bool },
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
    pub const fn label(self, locale: UiLocale) -> &'static str {
        match self {
            EqChannel::Brightness => locale.pick("亮度", "Brightness"),
            EqChannel::Contrast => locale.pick("对比度", "Contrast"),
            EqChannel::Saturation => locale.pick("饱和度", "Saturation"),
            EqChannel::Gamma => locale.pick("伽马", "Gamma"),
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

/// Maps a player [`Command`] onto its arbitration [`ControlledStateKey`], if governed
/// by per-session ownership (`SessionOwnership`).
pub const fn controlled_state_key_for_command(cmd: &Command) -> Option<ControlledStateKey> {
    match cmd {
        Command::SetSpeed(_) => Some(ControlledStateKey::PlaybackSpeed),
        Command::SetAspect(_) => Some(ControlledStateKey::AspectRatio),
        Command::SelectSubtitle(_)
        | Command::NextSubtitle
        | Command::ToggleSubtitles
        | Command::SelectSecondarySubtitle(_)
        | Command::ToggleSecondarySubtitles => Some(ControlledStateKey::SubtitleSelection),
        Command::SetDeinterlace(_) => Some(ControlledStateKey::Deinterlace),
        Command::SetAudioEqPreset(_) => Some(ControlledStateKey::AudioEq),
        _ => None,
    }
}
