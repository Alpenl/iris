//! Semantic playback models, events, commands, and remote media descriptors.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::library::Kind;
use crate::media_uri::MediaUri;
use crate::photo::{ExifSummary, Photo};
use crate::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, AudioPassthroughMode, DEFAULT_AUDIO_GAIN_DB,
    DEFAULT_AUDIO_MIX_DB, DEFAULT_MAX_VOLUME, DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUB_POS,
    DeinterlaceMode, MAX_AUDIO_DELAY, MAX_SPEED, MAX_SUB_DELAY, MIN_SPEED, VideoEqProfile,
};

pub const SPEED_STEPS: &[f64] = &[
    MIN_SPEED, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, MAX_SPEED,
];

/// Converts an Iris UI/setting volume percentage (`0..=200`) to mpv's `volume` property (#314).
///
/// mpv applies cubic amplitude gain `(mpv_volume / 100)^3`, which makes `20%` roughly `-42 dB`
/// (far quieter than HTML5/browser players' `-14 dB`). Mapping `0..=100%` via cube root
/// `100 * cbrt(p / 100)` yields linear amplitude gain aligned with mainstream players while
/// keeping `100..=200%` mapped 1:1 to preserve mpv's full `+18 dB` boost headroom.
pub fn ui_volume_to_mpv(ui_volume: f64) -> f64 {
    if !ui_volume.is_finite() || ui_volume <= 0.0 {
        0.0
    } else if ui_volume < DEFAULT_MAX_VOLUME {
        DEFAULT_MAX_VOLUME * (ui_volume / DEFAULT_MAX_VOLUME).cbrt()
    } else {
        ui_volume
    }
}

/// Inverse of [`ui_volume_to_mpv`]: converts mpv's `volume` property back to Iris UI percentage.
pub fn mpv_volume_to_ui(mpv_volume: f64) -> f64 {
    if !mpv_volume.is_finite() || mpv_volume <= 0.0 {
        0.0
    } else if mpv_volume < DEFAULT_MAX_VOLUME {
        let ui = DEFAULT_MAX_VOLUME * (mpv_volume / DEFAULT_MAX_VOLUME).powi(3);
        let rounded = ui.round();
        if (ui - rounded).abs() < 1e-6 {
            rounded
        } else {
            ui
        }
    } else {
        mpv_volume
    }
}

pub fn step_speed(current: f64, dir: isize) -> f64 {
    let mut presets = SPEED_STEPS.iter().copied();
    match dir.signum() {
        1 => presets.find(|&speed| speed > current).unwrap_or(MAX_SPEED),
        -1 => presets.rfind(|&speed| speed < current).unwrap_or(MIN_SPEED),
        _ => current,
    }
}

/// Adjusts `current` playback speed by `delta_cents` hundredths (`±0.01×`),
/// clamped to `[MIN_SPEED, MAX_SPEED]` with exact centesimal rounding so
/// repeated fine steps never accumulate floating-point drift.
pub fn step_speed_by_cents(current: f64, delta_cents: i32) -> f64 {
    let min_cents = (MIN_SPEED * 100.0).round() as i32;
    let max_cents = (MAX_SPEED * 100.0).round() as i32;
    let base = if current.is_finite() {
        current.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        1.0
    };
    let current_cents = (base * 100.0).round() as i32;
    let next_cents = current_cents
        .saturating_add(delta_cents)
        .clamp(min_cents, max_cents);
    f64::from(next_cents) / 100.0
}

pub fn format_time(t: f64) -> String {
    let total = t.max(0.) as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Semantic player command preconditions for clean localized UI presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerActionError {
    NotSeekable,
    InvalidAbRange,
    NoVisualMedia,
    InvalidSubtitlePath,
    SubtitleFileNotFound,
    /// The subtitle backend could not load an otherwise readable file.
    SubtitleLoadFailed,
    /// mpv takes UTF-8 paths; a lossy conversion would name a different file.
    NonUnicodePath,
}

impl std::fmt::Display for PlayerActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSeekable => f.write_str("Current media does not support seeking"),
            Self::InvalidAbRange => {
                f.write_str("A-B loop requires a finite range in current seekable media")
            }
            Self::NoVisualMedia => f.write_str("LUT preview requires loaded visual media"),
            Self::InvalidSubtitlePath => f.write_str(
                "remote or internal mpv protocols are not allowed in local subtitle path",
            ),
            Self::SubtitleFileNotFound => {
                f.write_str("subtitle path does not exist or is not a regular file")
            }
            Self::SubtitleLoadFailed => f.write_str("the player could not load the subtitle file"),
            Self::NonUnicodePath => f.write_str("path is not valid Unicode and cannot reach mpv"),
        }
    }
}

impl std::error::Error for PlayerActionError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AspectMode {
    #[default]
    Original,
    Ratio16x9,
    Ratio4x3,
    Ratio21x9,
    FillCrop,
}

impl AspectMode {
    pub fn next(self) -> Self {
        match self {
            AspectMode::Original => AspectMode::Ratio16x9,
            AspectMode::Ratio16x9 => AspectMode::Ratio4x3,
            AspectMode::Ratio4x3 => AspectMode::Ratio21x9,
            AspectMode::Ratio21x9 => AspectMode::FillCrop,
            AspectMode::FillCrop => AspectMode::Original,
        }
    }
}

/// Maximum UTF-8 byte length retained for live observed `sub-text` cues (4 KiB),
/// preventing oversized styled ASS blobs from flooding state updates.
pub const MAX_SUB_TEXT_BYTES: usize = 4 * 1024;

/// Normalizes and bounds an observed mpv `sub-text` cue to at most
/// [`MAX_SUB_TEXT_BYTES`] UTF-8 bytes on a valid character boundary.
pub(super) fn bound_sub_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().any(is_forbidden_sub_text_char) {
        return None;
    }
    if trimmed.len() <= MAX_SUB_TEXT_BYTES {
        return Some(trimmed.to_owned());
    }
    let end = trimmed.floor_char_boundary(MAX_SUB_TEXT_BYTES);
    let bounded = trimmed[..end].trim_end();
    (!bounded.is_empty()).then(|| bounded.to_owned())
}

fn is_forbidden_sub_text_char(ch: char) -> bool {
    crate::text::is_disallowed_multiline_char(ch)
}

pub(in crate::player) const MAX_EXTERNAL_TRACK_URL_BYTES: usize = 16 * 1024;

#[inline]
pub(in crate::player) fn is_memory_track_url(url: &str) -> bool {
    url.get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("memory://"))
}

#[inline]
pub(in crate::player) fn has_forbidden_external_track_url_char(url: &str) -> bool {
    if is_memory_track_url(url) {
        crate::text::has_disallowed_multiline_char(url)
    } else {
        crate::text::has_control_or_bidi(url)
    }
}

/// Keeps audio-device names safe for structured mpv commands and UI labels.
/// Device names are opaque to Iris, so any control or bidi character makes the
/// input unusable and falls back to mpv's automatic device selection.
pub(super) fn sanitize_audio_device(raw: &str) -> String {
    let clean = raw.trim();
    if clean.is_empty() || crate::text::has_control_or_bidi(clean) {
        "auto".into()
    } else {
        clean.to_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Audio,
    Sub,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub id: i64,
    pub kind: TrackKind,
    pub title: String,
    pub lang: String,
    pub codec: String,
    pub selected: bool,
    pub external: bool,
    pub external_path: Option<String>,
    pub is_text_codec: bool,
}

impl Track {
    /// Returns whether this track is a text-based subtitle track whose cues can
    /// be read as text (excluding audio and bitmap/image subtitle codecs such as
    /// PGS, VobSub, DVD, DVB, and XSUB).
    pub fn is_readable_text_subtitle(&self) -> bool {
        self.kind == TrackKind::Sub && self.is_text_codec
    }
}

/// Tags of the loaded file, as merged by mpv from the container and its streams.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub lyrics: Option<Arc<str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chapter {
    pub title: String,
    pub time: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevice {
    pub name: String,
    pub description: String,
}

/// External subtitle attachment for [`RemoteMediaRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteSubtitle {
    /// HTTP(S) subtitle without independent custom headers, loaded through the relay.
    Url(String),
    /// Pre-fetched subtitle text loaded via `sub-add` `"memory://<content>"`,
    /// isolating third-party or custom-header subtitles from main stream credentials.
    InlineText(String),
}

pub(super) fn fetch_subtitle(
    url: &url::Url,
    headers: &BTreeMap<String, String>,
    credentials: &url::Url,
    scope: &iris_base::net::http_client::NetworkScope,
    cancel: &iris_base::net::http_client::HttpCancel,
) -> Result<String> {
    let body = iris_base::net::http_client::fetch_subtitle_bytes(
        url.clone(),
        headers,
        credentials,
        scope,
        cancel,
    )?;
    let mut text = String::from_utf8(body).context("subtitle payload is not UTF-8")?;
    let start = text.len() - subtitle_text(&text)?.len();
    text.drain(..start);
    Ok(text)
}

pub(super) fn subtitle_text(text: &str) -> Result<&str> {
    let text = text.trim_start_matches('\u{feff}');
    let header = text.trim_start();
    let starts = |magic: &str| {
        header
            .get(..magic.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(magic))
    };
    if header.is_empty()
        || text.len() > 8 * 1024 * 1024
        || text.contains('\0')
        || text.chars().any(is_forbidden_sub_text_char)
        || ["# mpv EDL", "#EXTM3U", "[playlist]", "<asx", "<?xml"]
            .into_iter()
            .any(starts)
    {
        bail!("invalid external subtitle text");
    }
    Ok(text)
}

/// Request descriptor for opening a direct HTTP(S) or plugin-resolved media stream.
#[derive(Clone, Debug)]
pub struct RemoteMediaRequest {
    pub uri: MediaUri,
    pub title: String,
    pub playback_url: String,
    pub headers: BTreeMap<String, String>,
    pub kind: Kind,
    pub is_live: bool,
    pub photo: Option<Photo>,
    pub subtitles: Vec<RemoteSubtitle>,
}

#[derive(Clone, Debug, Default)]
pub struct MediaStats {
    pub file_name: String,
    pub file_size: u64,
    pub file_format: String,
    pub resolution: Option<(i64, i64)>,
    pub video_codec: String,
    pub video_fps: Option<f64>,
    /// Static container/stream average video bitrate (`current-tracks/video/demux-bitrate`, bps).
    pub video_stream_bitrate: Option<f64>,
    /// Live dynamic video packet bitrate (`video-bitrate`, bps).
    pub video_bitrate: Option<f64>,
    pub pixel_format: String,
    pub video_primaries: String,
    pub video_gamma: String,
    pub video_sig_peak: Option<f64>,
    pub video_colormatrix: String,
    pub hwdec: String,
    /// Video output (presentation) dropped frames (`frame-drop-count`).
    pub dropped_frames: Option<i64>,
    /// Decoder dropped frames (`decoder-frame-drop-count`).
    pub decoder_dropped_frames: Option<i64>,
    pub audio_codec: String,
    pub audio_channels: String,
    pub audio_sample_rate: Option<i64>,
    pub audio_bitrate: Option<f64>,
    pub photo_colour: Option<&'static str>,
    pub photo_exif: Option<ExifSummary>,
}

/// Read-only backend diagnostic snapshot exposed for integration verification.
#[derive(Clone, Debug, Default)]
pub struct BackendDiagnostics {
    pub mpv_version: String,
    pub ffmpeg_version: String,
    pub access_references: String,
    pub demuxer: String,
    pub file_format: String,
    pub vf: String,
    pub out_pixel_format: String,
    pub avsync: Option<f64>,
    pub track_count: u32,
    pub paused: bool,
}

/// Completion outcome for an asynchronous mpv `screenshot-to-file` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenshotCompletion {
    pub id: u64,
    pub path: PathBuf,
    pub error: Option<i32>,
}

#[derive(Debug)]
#[cfg_attr(test, derive(Clone, PartialEq))]
pub enum SessionEvent {
    Seek,
    CommandReply {
        id: u64,
        error: i32,
    },
    /// First playloop observation after the matching step command ran.
    StepObserved {
        id: u64,
        waiting_for_pause: bool,
    },
    Position(f64),
    Duration(f64),
    Seekable(bool),
    Paused(bool),
    Volume(f64),
    Muted(bool),
    Speed(f64),
    Width(i64),
    Height(i64),
    VideoCodec(String),
    Hardware(String),
    Subtitles(bool),
    SubtitleTrack(String),
    SecondarySubtitles(bool),
    SecondarySubtitleTrack(String),
    SubDelay(f64),
    SubPos(i64),
    SecondarySubPos(i64),
    SubTextChanged(Option<String>),
    SecondarySubTextChanged(Option<String>),
    Ended(bool),
    Audio(String),
    AudioParameters {
        track: String,
        parameters: Box<super::AudioParameters>,
    },
    AudioBitrate(Option<u64>),
    AudioDelay(f64),
    Rotation(i64),
    SourceRotation(i64),
    LoopFile(bool),
    AbStart(Option<f64>),
    AbEnd(Option<f64>),
    Chapter(i64),
    ChaptersChanged,
    TracksChanged,
    Buffering(bool),
    CacheEnd(Option<f64>),
    /// The output device list changed (hotplug), or its initial value on startup.
    AudioDevices(Vec<AudioDevice>),
    Loaded,
    /// Backend barrier after initial buffering or a seek. Only the first
    /// restart of a local photo becomes a public load notification.
    PlaybackRestart,
    Reconfigured,
    QueueOverflow,
    Error(i32),
}

/// Event metadata retained from mpv's ordered event stream.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone, PartialEq))]
pub struct SessionUpdate {
    pub(super) playlist_entry_id: Option<i64>,
    pub(super) event: SessionEvent,
}

/// Only the latest accepted seek can settle the playback clock. mpv's command
/// reply precedes Seek, and positions already queued before Seek are stale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SeekStatus {
    #[default]
    Settled,
    Submitted(u64),
    /// A subtitle or backward step can finish without emitting Seek.
    Stepping(u64),
    /// A real step seek has started. A provisional time-pos can be the
    /// requested subtitle time rather than the frame mpv displays.
    LandingStep(u64),
    /// mpv plays a frame and pauses again. A reply can precede both events.
    AdvancingFrame(u64),
    AwaitingFramePause,
    AwaitingSeek,
    AwaitingPosition,
}

impl SeekStatus {
    pub fn is_step(self) -> bool {
        matches!(self, Self::Stepping(_) | Self::LandingStep(_)) || self.advancing_frame()
    }

    pub const fn advancing_frame(self) -> bool {
        matches!(self, Self::AdvancingFrame(_) | Self::AwaitingFramePause)
    }

    pub(super) fn step_receipt(self) -> Option<u64> {
        match self {
            Self::Stepping(id) | Self::AdvancingFrame(id) | Self::LandingStep(id) => Some(id),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlaybackState {
    pub seek_status: SeekStatus,
    /// Exact presentation target for a paused seek. Only audio playback uses
    /// this after the transport barrier. Video follows its decoded frame.
    pub paused_seek_target: Option<f64>,
    /// A native chapter selection may precede its chapter property update.
    pub chapter_target: Option<usize>,
    /// Pause property values can be coalesced or repeat across several commands.
    pub pause_receipt: Option<u64>,
    pub time_pos: f64,
    pub duration: f64,
    pub paused: bool,
    pub volume: f64,
    pub max_volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub video_size: (i64, i64),
    pub video_codec: String,
    pub hwdec: String,
    pub subs_visible: bool,
    pub secondary_subs_visible: bool,
    pub secondary_sub: String,
    pub sub_delay: f64,
    pub sub_pos: i64,
    pub secondary_sub_pos: i64,
    pub current_sub_text: Option<String>,
    pub secondary_sub_text: Option<String>,
    pub ended: bool,
    pub audio: String,
    /// Changes on requested and observed track switches, even if mpv coalesces aid changes.
    pub audio_track_revision: u64,
    pub audio_parameters: super::AudioParameters,
    pub audio_delay: f64,
    pub rotation: i64,
    pub loop_file: bool,
    pub ab_start: Option<f64>,
    pub ab_end: Option<f64>,
    pub aspect: AspectMode,
    pub hflip: bool,
    pub vflip: bool,
    pub tracks: Vec<Track>,
    pub chapters: Arc<[Chapter]>,
    pub tags: MediaTags,
    pub current_chapter: i64,
    pub photo_colour: Option<&'static str>,
    pub photo_exif: Option<ExifSummary>,
    pub buffering: bool,
    /// Absolute timestamp (seconds) of the end of mpv's demuxer cache (`demuxer-cache-time`).
    pub cache_end: Option<f64>,
    pub is_live: bool,
    pub eq_brightness: i64,
    pub eq_contrast: i64,
    pub eq_saturation: i64,
    pub eq_gamma: i64,
    pub deinterlace: DeinterlaceMode,
    pub audio_channels: AudioChannelsMode,
    pub audio_passthrough: AudioPassthroughMode,
    pub audio_normalize_downmix: bool,
    pub audio_lfe_downmix: bool,
    pub audio_center_mix_db: f64,
    pub audio_surround_mix_db: f64,
    pub audio_gain_db: f64,
    pub audio_eq_preset: AudioEqPreset,
    pub audio_device: String,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            seek_status: SeekStatus::Settled,
            paused_seek_target: None,
            chapter_target: None,
            pause_receipt: None,
            time_pos: 0.,
            duration: 0.,
            paused: false,
            volume: 100.,
            max_volume: DEFAULT_MAX_VOLUME,
            muted: false,
            speed: 1.,
            video_size: (0, 0),
            video_codec: String::new(),
            hwdec: String::new(),
            subs_visible: true,
            secondary_subs_visible: true,
            secondary_sub: String::new(),
            sub_delay: 0.,
            sub_pos: DEFAULT_SUB_POS,
            secondary_sub_pos: DEFAULT_SECONDARY_SUB_POS,
            current_sub_text: None,
            secondary_sub_text: None,
            ended: false,
            audio: String::new(),
            audio_track_revision: 0,
            audio_parameters: Default::default(),
            audio_delay: 0.,
            rotation: 0,
            loop_file: false,
            ab_start: None,
            ab_end: None,
            aspect: AspectMode::Original,
            hflip: false,
            vflip: false,
            tracks: Vec::new(),
            chapters: Arc::default(),
            tags: MediaTags::default(),
            current_chapter: -1,
            photo_colour: None,
            photo_exif: None,
            buffering: false,
            cache_end: None,
            is_live: false,
            eq_brightness: 0,
            eq_contrast: 0,
            eq_saturation: 0,
            eq_gamma: 0,
            deinterlace: DeinterlaceMode::Auto,
            audio_channels: AudioChannelsMode::default(),
            audio_passthrough: AudioPassthroughMode::default(),
            audio_normalize_downmix: false,
            audio_lfe_downmix: false,
            audio_center_mix_db: DEFAULT_AUDIO_MIX_DB,
            audio_surround_mix_db: DEFAULT_AUDIO_MIX_DB,
            audio_gain_db: DEFAULT_AUDIO_GAIN_DB,
            audio_eq_preset: AudioEqPreset::Flat,
            audio_device: "auto".into(),
        }
    }
}

/// Subtitle display slot shared by track selection and external-file attachment.
///
/// Primary maps to mpv `sid` (bottom), secondary maps to mpv `secondary-sid` (top).
/// The two slots are exclusive: a track can occupy at most one slot at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleSlot {
    Primary,
    Secondary,
}

impl PlaybackState {
    // All native and plugin tables are ordered. At duplicate native
    // timestamps the last chapter wins, including at the end of the file.
    fn chapter_at_or_before(&self, time: f64) -> Option<usize> {
        let (last, rest) = self.chapters.split_last()?;
        if last.time <= time {
            Some(rest.len())
        } else {
            rest.partition_point(|chapter| chapter.time <= time)
                .checked_sub(1)
        }
    }

    /// Hover labels anticipate the boundary by 50 ms. Transport uses exact time.
    pub fn chapter_index_at(&self, time: f64) -> Option<(usize, &Chapter)> {
        let index = self.chapter_at_or_before(time + 0.05)?;
        Some((index, &self.chapters[index]))
    }

    pub(super) fn update_timeline_chapter(&mut self) {
        self.current_chapter = self
            .chapter_at_or_before(self.time_pos)
            .map_or(-1, |i| i as i64);
    }

    /// Resolve the chapter before notifying scoped streams or retiring a
    /// candidate. With keep-open=yes mpv accepts "add chapter 1" past the
    /// last chapter without seeking. Submit only a validated target.
    pub fn resolve_chapter_command(
        &self,
        command: Command,
        plugin_timeline: bool,
    ) -> Option<Command> {
        let index = match command {
            Command::SelectChapter(index) => index,
            Command::NextChapter => match self.chapter_target.filter(|_| !plugin_timeline) {
                Some(target) => target.checked_add(1)?,
                None => usize::try_from(self.current_chapter.saturating_add(1)).ok()?,
            },
            // Native previous chapter has a restart-current/rewind-to-zero
            // policy of its own, even when already on chapter zero.
            Command::PrevChapter if !plugin_timeline => {
                return (!self.chapters.is_empty()).then_some(command);
            }
            Command::PrevChapter => usize::try_from(self.current_chapter.saturating_sub(1)).ok()?,
            _ => return Some(command),
        };
        let chapter = self.chapters.get(index)?;
        Some(if plugin_timeline {
            Command::SeekAbsolute(chapter.time)
        } else {
            Command::SelectChapter(index)
        })
    }

    pub(super) fn percent_seconds(&self, percent: f64) -> Option<f64> {
        (!self.is_live && self.duration.is_finite() && self.duration > 0.)
            .then(|| percent.clamp(0., 100.) / 100. * self.duration)
    }

    pub fn reset_transport(&mut self) {
        self.paused_seek_target = None;
        self.pause_receipt = None;
        self.seek_status = SeekStatus::Settled;
        self.chapter_target = None;
    }

    pub fn track_submission(&mut self, command: &Command, receipt: u64) {
        match command.transport_effect() {
            TransportEffect::Pause => {
                self.pause_receipt = Some(receipt);
                if self.seek_status.advancing_frame() {
                    // The new command owns pause now. In particular an explicit
                    // resume may prevent the automatic frame pause altogether.
                    self.seek_status = SeekStatus::Stepping(receipt);
                }
            }
            TransportEffect::Seek => {
                self.paused_seek_target = match *command {
                    Command::SeekAbsolute(seconds) => Some(seconds),
                    Command::SeekPercent(percent) => self.percent_seconds(percent),
                    _ => None,
                }
                .filter(|&target| {
                    self.paused && !self.is_live && (0.0..self.duration).contains(&target)
                });
                self.chapter_target = match command {
                    Command::SelectChapter(target)
                        if usize::try_from(self.current_chapter).ok() != Some(*target) =>
                    {
                        Some(*target)
                    }
                    _ => None,
                };
                self.seek_status = SeekStatus::Submitted(receipt);
            }
            TransportEffect::Step => {
                self.paused_seek_target = None;
                self.chapter_target = None;
                self.seek_status = if matches!(command, Command::FrameStep) {
                    SeekStatus::AdvancingFrame(receipt)
                } else {
                    SeekStatus::Stepping(receipt)
                };
            }
            _ => {}
        }
    }

    /// Called for admitted events only, after filtering by playlist entry.
    pub fn observe_transport(&mut self, event: &SessionEvent) {
        match *event {
            SessionEvent::CommandReply { id, error } => {
                if self.pause_receipt == Some(id) {
                    self.pause_receipt = None;
                }
                if self.seek_status.step_receipt() == Some(id) && error < 0 {
                    self.seek_status = SeekStatus::Settled;
                } else if self.seek_status == SeekStatus::Submitted(id) {
                    self.seek_status = if error < 0 {
                        self.paused_seek_target = None;
                        self.chapter_target = None;
                        SeekStatus::Settled
                    } else {
                        SeekStatus::AwaitingSeek
                    };
                }
            }
            SessionEvent::StepObserved {
                id,
                waiting_for_pause,
            } if self.seek_status.step_receipt() == Some(id) => {
                self.seek_status =
                    if waiting_for_pause && self.seek_status == SeekStatus::AdvancingFrame(id) {
                        SeekStatus::AwaitingFramePause
                    } else {
                        SeekStatus::Settled
                    };
            }
            SessionEvent::Paused(true) if self.seek_status == SeekStatus::AwaitingFramePause => {
                self.seek_status = SeekStatus::Settled;
            }
            SessionEvent::Paused(false) => self.paused_seek_target = None,
            SessionEvent::Ended(true) => {
                self.paused_seek_target = None;
                self.chapter_target = None;
                if self.seek_status.is_step() {
                    self.seek_status = SeekStatus::Settled;
                }
            }
            SessionEvent::ChaptersChanged => self.chapter_target = None,
            SessionEvent::Chapter(value)
                if self.chapter_target == usize::try_from(value).ok()
                    || self.seek_status == SeekStatus::Settled =>
            {
                self.chapter_target = None;
            }
            SessionEvent::Seek if let SeekStatus::Stepping(id) = self.seek_status => {
                self.seek_status = SeekStatus::LandingStep(id);
            }
            SessionEvent::Seek
                if !matches!(
                    self.seek_status,
                    SeekStatus::Submitted(_) | SeekStatus::LandingStep(_)
                ) =>
            {
                if self.seek_status != SeekStatus::AwaitingSeek {
                    // Native seeks have no corresponding submitted target.
                    self.paused_seek_target = None;
                }
                self.seek_status = SeekStatus::AwaitingPosition;
            }
            SessionEvent::Position(position)
                if self.seek_status == SeekStatus::AwaitingPosition =>
            {
                // Reject a different landing before holding a paused target. mpv's
                // default 200 ms output buffer is in wall time, so the initial
                // estimate can differ by one buffer scaled by playback speed.
                const AUDIO_BUFFER_SECS: f64 = 0.2;
                self.paused_seek_target = self.paused_seek_target.filter(|target| {
                    (position - target).abs() <= AUDIO_BUFFER_SECS * self.speed.max(1.)
                });
                self.seek_status = SeekStatus::Settled;
                if self.chapter_target == usize::try_from(self.current_chapter).ok() {
                    self.chapter_target = None;
                }
            }
            SessionEvent::QueueOverflow | SessionEvent::Error(_) => self.reset_transport(),
            _ => {}
        }
    }

    /// Approximate buffered duration ahead of `time_pos` in seconds, derived
    /// from mpv's absolute `demuxer-cache-time` endpoint.
    pub fn cache_duration(&self) -> f64 {
        match self.cache_end {
            Some(end) if end.is_finite() && self.time_pos.is_finite() => {
                (end - self.time_pos.max(0.)).max(0.)
            }
            _ => 0.,
        }
    }
}

/// Timeline and pause effects of a successful submission, after chapter
/// resolution and validation. A consumed no-op has no transport effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportEffect {
    None,
    Pause,
    Seek,
    /// Discrete navigation such as a frame step may emit no Seek event.
    Step,
}

impl TransportEffect {
    pub fn repositions(self) -> bool {
        matches!(self, Self::Seek)
    }
}

pub enum Command {
    TogglePlayback,
    SetPaused(bool),
    SeekRelative(f64),
    SeekAbsolute(f64),
    SeekPercent(f64),
    SeekPercentFast(f64),
    FrameStep,
    FrameBackStep,
    SetMute(bool),
    ToggleMute,
    VolumeBy(f64),
    SetVolume(f64),
    SetVolumeBoost(bool),
    SetSpeed(f64),
    SetSubVisibility(bool),
    ToggleSubtitles,
    NextSubtitle,
    SelectSubtitle(Option<i64>),
    SelectSecondarySubtitle(Option<i64>),
    ToggleSecondarySubtitles,
    SubSeekPrev,
    SubSeekNext,
    SubDelayBy(f64),
    SetSubDelay(f64),
    SetSubPos(i64),
    SetSecondarySubPos(i64),
    SetSubStyle {
        font: String,
        border_size: f64,
        shadow_offset: f64,
        back_opacity: u8,
        ass_override: AssOverride,
    },
    LoadSubtitle {
        path: PathBuf,
        slot: SubtitleSlot,
    },
    NextAudio,
    SelectAudio(Option<i64>),
    AudioDelayBy(f64),
    SetAudioDelay(f64),
    SetAudioPitchCorrection(bool),
    SetAudioDevice(String),
    SetDeinterlace(DeinterlaceMode),
    SetAudioChannels(AudioChannelsMode),
    SetAudioPassthrough(AudioPassthroughMode),
    SetAudioNormalizeDownmix(bool),
    SetAudioDownmixLevels {
        center_db: f64,
        surround_db: f64,
        lfe_downmix: bool,
    },
    SetAudioGainDb(f64),
    SetAudioEqPreset(AudioEqPreset),
    SetLoop(bool),
    SetAbLoop {
        start: f64,
        end: f64,
    },
    CycleAbLoop,
    ClearAbLoop,
    SetAspect(AspectMode),
    SetVideoEq {
        brightness: i64,
        contrast: i64,
        saturation: i64,
        gamma: i64,
    },
    ApplyVideoEqProfile(VideoEqProfile),
    ResetVideoEq,
    RotateMedia(i64),
    ToggleHFlip,
    ToggleVFlip,
    NextChapter,
    PrevChapter,
    SelectChapter(usize),
    Screenshot {
        path: PathBuf,
        with_subs: bool,
    },
}

impl Command {
    /// Resolve both relative user steps and absolute plugin requests on the same
    /// millisecond grid. Reject invalid input before changing either subtitle slot.
    pub fn delay_seconds(&self, state: &PlaybackState) -> Option<f64> {
        let (value, limit) = match *self {
            Self::SetSubDelay(v) => (v, MAX_SUB_DELAY),
            Self::SubDelayBy(delta) => (state.sub_delay + delta, MAX_SUB_DELAY),
            Self::SetAudioDelay(v) => (v, MAX_AUDIO_DELAY),
            Self::AudioDelayBy(delta) => (state.audio_delay + delta, MAX_AUDIO_DELAY),
            _ => return None,
        };
        value.is_finite().then(|| {
            let ms = (value.clamp(-limit, limit) * 1000.).round() as i32;
            f64::from(ms) / 1000.
        })
    }

    pub fn transport_effect(&self) -> TransportEffect {
        match self {
            Self::SetPaused(_) | Self::TogglePlayback => TransportEffect::Pause,
            Self::SeekRelative(v)
            | Self::SeekAbsolute(v)
            | Self::SeekPercent(v)
            | Self::SeekPercentFast(v)
                if v.is_finite() =>
            {
                TransportEffect::Seek
            }
            Self::FrameStep | Self::FrameBackStep | Self::SubSeekNext | Self::SubSeekPrev => {
                TransportEffect::Step
            }
            Self::NextChapter | Self::PrevChapter | Self::SelectChapter(_) => TransportEffect::Seek,
            _ => TransportEffect::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::subtitle_text;

    #[test]
    fn only_a_position_after_the_latest_seek_reply_and_seek_event_can_settle() {
        use super::{PlaybackState, SeekStatus, SessionEvent};
        let mut state = PlaybackState {
            seek_status: SeekStatus::Submitted(2),
            ..Default::default()
        };
        for event in [
            SessionEvent::CommandReply { id: 1, error: 0 },
            SessionEvent::Seek,
            SessionEvent::Position(3.),
        ] {
            state.observe_transport(&event);
            assert_eq!(state.seek_status, SeekStatus::Submitted(2));
        }
        state.observe_transport(&SessionEvent::CommandReply { id: 2, error: 0 });
        state.observe_transport(&SessionEvent::Position(4.));
        assert_eq!(state.seek_status, SeekStatus::AwaitingSeek);
        state.observe_transport(&SessionEvent::Seek);
        assert_eq!(state.seek_status, SeekStatus::AwaitingPosition);
        state.observe_transport(&SessionEvent::Position(9.));
        assert_eq!(state.seek_status, SeekStatus::Settled);
        for event in [
            SessionEvent::CommandReply { id: 3, error: -1 },
            SessionEvent::QueueOverflow,
            SessionEvent::Error(-1),
        ] {
            state.seek_status = SeekStatus::Submitted(3);
            state.observe_transport(&event);
            assert_eq!(state.seek_status, SeekStatus::Settled);
        }
    }

    #[test]
    fn rapid_native_next_commands_use_the_admitted_target_until_the_property_arrives() {
        use super::{Chapter, Command, PlaybackState, SeekStatus, SessionEvent};
        let mut state = PlaybackState {
            chapters: (0..3)
                .map(|n| Chapter {
                    time: n as f64,
                    title: n.to_string(),
                })
                .collect(),
            current_chapter: 0,
            ..Default::default()
        };
        for index in [1, 2] {
            let next = state
                .resolve_chapter_command(Command::NextChapter, false)
                .unwrap();
            assert!(matches!(
                next,
                Command::SelectChapter(target) if target == index
            ));
            state.track_submission(&next, index as u64);
        }
        // Older property updates must not retire the latest target.
        state.observe_transport(&SessionEvent::Chapter(1));
        assert!(
            state
                .resolve_chapter_command(Command::NextChapter, false)
                .is_none()
        );
        assert_eq!(state.seek_status, SeekStatus::Submitted(2));
        state.observe_transport(&SessionEvent::Chapter(2));
        assert_eq!(state.chapter_target, None);
        assert!(matches!(
            state.resolve_chapter_command(Command::PrevChapter, false),
            Some(Command::PrevChapter)
        ));
        state.track_submission(&Command::SelectChapter(2), 3);
        state.observe_transport(&SessionEvent::CommandReply { id: 3, error: -1 });
        assert_eq!(state.chapter_target, None);
        assert_eq!(state.seek_status, SeekStatus::Settled);
        // Re-selecting chapter zero may not emit a Chapter property.
        state.track_submission(&Command::SelectChapter(0), 4);
        assert_eq!(state.chapter_target, None);
        state.current_chapter = 1;
        assert!(matches!(
            state.resolve_chapter_command(Command::NextChapter, false),
            Some(Command::SelectChapter(2))
        ));
    }

    #[test]
    fn explicit_controls_can_take_over_an_unfinished_frame_step() {
        use super::{Command, PlaybackState, SeekStatus, SessionEvent};
        let mut state = PlaybackState::default();
        for paused in [false, true] {
            state.track_submission(&Command::FrameStep, 1);
            state.observe_transport(&SessionEvent::StepObserved {
                id: 1,
                waiting_for_pause: true,
            });
            assert_eq!(state.seek_status, SeekStatus::AwaitingFramePause);
            state.track_submission(&Command::SetPaused(paused), 2);
            state.observe_transport(&SessionEvent::CommandReply { id: 2, error: 0 });
            state.observe_transport(&SessionEvent::StepObserved {
                id: 2,
                waiting_for_pause: false,
            });
            assert_eq!(state.seek_status, SeekStatus::Settled);
        }
        state.track_submission(&Command::FrameStep, 3);
        state.track_submission(&Command::SeekAbsolute(5.), 4);
        state.observe_transport(&SessionEvent::StepObserved {
            id: 3,
            waiting_for_pause: true,
        });
        assert_eq!(state.seek_status, SeekStatus::Submitted(4));
        state.reset_transport();
        assert_eq!(state.seek_status, SeekStatus::Settled);
    }

    #[test]
    fn only_a_post_reply_step_observation_or_confirmed_seek_can_finish_a_step() {
        use super::{Command, PlaybackState, SeekStatus, SessionEvent};
        let mut state = PlaybackState::default();
        state.track_submission(&Command::SubSeekPrev, 1);
        state.track_submission(&Command::SubSeekNext, 2);
        state.observe_transport(&SessionEvent::StepObserved {
            id: 1,
            waiting_for_pause: false,
        });
        state.observe_transport(&SessionEvent::CommandReply { id: 2, error: 0 });
        assert_eq!(state.seek_status, SeekStatus::Stepping(2));
        state.observe_transport(&SessionEvent::StepObserved {
            id: 2,
            waiting_for_pause: false,
        });
        assert_eq!(state.seek_status, SeekStatus::Settled);
        state.track_submission(&Command::FrameBackStep, 3);
        state.observe_transport(&SessionEvent::CommandReply { id: 3, error: 0 });
        state.observe_transport(&SessionEvent::Seek);
        state.observe_transport(&SessionEvent::Position(1.));
        assert_eq!(state.seek_status, SeekStatus::LandingStep(3));
        state.observe_transport(&SessionEvent::StepObserved {
            id: 3,
            waiting_for_pause: false,
        });
        assert_eq!(state.seek_status, SeekStatus::Settled);
        for terminal in [
            SessionEvent::CommandReply { id: 4, error: -1 },
            SessionEvent::QueueOverflow,
            SessionEvent::Ended(true),
            SessionEvent::Error(-1),
        ] {
            state.track_submission(&Command::FrameStep, 4);
            state.observe_transport(&terminal);
            assert_eq!(state.seek_status, SeekStatus::Settled);
        }
    }

    #[test]
    fn external_subtitle_text_rejects_controls_and_bidi_overrides() {
        assert!(subtitle_text("WEBVTT\r\n\r\n00:00.000 --> 00:01.000\r\nHello").is_ok());
        for raw in [
            "caption\u{061c}",
            "caption\u{200e}",
            "caption\u{202e}",
            "caption\u{2066}",
            "caption\u{feff}",
            "caption\u{001b}",
        ] {
            assert!(subtitle_text(raw).is_err(), "{raw:?}");
        }
    }
}
