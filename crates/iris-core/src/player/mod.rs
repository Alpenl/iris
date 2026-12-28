//! Viewport-owned playback session, structured `loadfile_with_options` dispatch,
//! and explicit `PlayerMachine` state transitions.

mod audio;
mod backend;
mod enhance;
mod events;
#[cfg(test)]
mod fixtures;
mod inspect;
mod loudness;
mod machine;
mod model;
mod prepare;
mod preview;
mod recovery;
mod relay;
mod scoped;
mod study;
pub use study::{FrameCapture, VideoFrame, audio_segment};
mod subtitle_repair;
mod time_parse;

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use futures::channel::mpsc::UnboundedReceiver;
use iris_base::rt::CheckedIdCounter;
use iris_mpv::{Mpv, RenderHandle};
use machine::{
    FailedEnhancements, MediaIdentity, MediaSourceState, OpeningTransport, PlayerMachine,
};
use relay::PlaybackRelay;
use serde_json::json;

use crate::archive::ArchiveStaging;
use crate::library::Kind;
use crate::logging;
use crate::media_uri::MediaUri;
use crate::photo::{Photo, PhotoBackground};
use crate::settings::{DEFAULT_SUB_SCALE, Hwdec, Settings};
use iris_base::net::http_client::{origin_headers, validate_stream_url};

pub use audio::{
    AudioAnalysisFrame, AudioAnalysisMode, AudioLevel, AudioParameters, SPECTRUM_EDGES_HZ,
};
pub use enhance::ExternalTrack;
pub use inspect::{
    PhotoFormat, PlaybackSnapshotInput, format_audio_codec_label, format_container_label,
    format_photo_label, format_video_codec_badge, format_video_codec_label,
};
pub use loudness::{CURVE_POINTS, LoudnessKey, LoudnessScan, smooth_curve};
pub use machine::coalesce_updates;
pub use model::{
    AspectMode, AudioDevice, BackendDiagnostics, Chapter, Command, MAX_SUB_TEXT_BYTES, MediaStats,
    MediaTags, PlaybackState, PlayerActionError, RemoteMediaRequest, RemoteSubtitle, SPEED_STEPS,
    ScreenshotCompletion, SeekStatus, SessionEvent, SessionUpdate, SubtitleSlot, Track, TrackKind,
    TransportEffect, format_time, mpv_volume_to_ui, step_speed, step_speed_by_cents,
    ui_volume_to_mpv,
};
pub use prepare::{
    Prepared, PreparedDirectory, UnreadablePhoto, prepare, prepare_archive, prepare_queue,
};
pub use preview::{
    MAX_FIRST_FRAME_CACHE, MAX_HOVER_CACHE, MAX_THUMB_CACHE, PreviewEvent, PreviewFrame,
    SWIPE_FRAME_SIDE, VideoPreviewService, decode_swipe_frame, quantize_preview_secs,
    thumbnail_target_secs,
};
pub use recovery::{ActiveVideoTrack, ActiveVideoTrackRequest, VideoRecoveryHandle};
#[doc(hidden)]
pub use relay::fuzz_hls;
pub use scoped::{ScopedAttachment, ScopedPlayback, ScopedStart, ScopedStream, StreamProfile};
pub use time_parse::parse_jump_timestamp;

/// Validated CPU preview LUT filter provider (decoupled from plugin file/artifact internals).
pub trait MonitorLutFilter: Send + Sync {
    fn filter_spec(&self) -> Result<String>;
}

/// Session-scoped monotonic command receipt generator (no process-wide static).
#[derive(Clone)]
struct CommandReceipts(Arc<CheckedIdCounter>);

impl CommandReceipts {
    fn new() -> Self {
        Self(Arc::new(CheckedIdCounter::new(1)))
    }

    fn next(&self) -> Result<u64> {
        self.0
            .next()
            .filter(|id| *id < backend::STEP_OBSERVER_BASE)
            .ok_or_else(|| anyhow!("exhausted mpv command receipt identifiers"))
    }
}

/// mpv only takes UTF-8 paths. A lossy conversion would name a different file, and
/// for `screenshot-to-file` it could overwrite one.
fn mpv_path(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| PlayerActionError::NonUnicodePath.into())
}

/// Active plugin-attached enhancements owned for the current media lifecycle.
struct PluginEnhancements {
    tracks: enhance::TrackState,
    timeline_owner: Option<String>,
    monitor_lut: Option<Arc<dyn MonitorLutFilter>>,
    retired_luts: Vec<(u64, Arc<dyn MonitorLutFilter>)>,
    loading_luts: Vec<Arc<dyn MonitorLutFilter>>,
}

impl PluginEnhancements {
    fn new(receipts: CommandReceipts) -> Self {
        Self {
            tracks: enhance::TrackState::new(receipts),
            timeline_owner: None,
            monitor_lut: None,
            retired_luts: Vec::new(),
            loading_luts: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Default)]
enum PhotoResolution {
    #[default]
    Fit,
    Detail,
    // Apply the latest requested view only when mpv has replaced the
    // detail buffer. Otherwise it downscales the old full image first.
    Refitting {
        detail_edge: i64,
        zoom: f64,
        pan: [f64; 2],
    },
}

/// Visual orientation and subtitle safe-area state for the active viewport.
#[derive(Default)]
struct VisualTransform {
    extra_rotate: u16,
    source_rotation: u16,
    subtitle_inset: f64,
    photo_resolution: PhotoResolution,
}

impl VisualTransform {
    fn reset_media(&mut self) {
        self.extra_rotate = 0;
        self.source_rotation = 0;
        self.photo_resolution = PhotoResolution::Fit;
    }
}

#[derive(Default)]
struct AdjustmentReceipts {
    primary_track: Option<u64>,
    secondary_track: Option<u64>,
    speed: Option<u64>,
    sub_delay: Option<u64>,
    audio_delay: Option<u64>,
}

pub struct Session {
    mpv: Arc<Mpv>,
    mpv_has_zlib: bool,
    event_pump: backend::EventPump,
    analysis_mode: AudioAnalysisMode,
    next_analysis_id: u64,
    event_rx: RefCell<Option<UnboundedReceiver<SessionUpdate>>>,
    receipts: CommandReceipts,
    adjustments: AdjustmentReceipts,
    relay_budget: relay::RelayWorkerBudget,
    video_recovery: VideoRecoveryHandle,
    machine: PlayerMachine,
    enhancements: PluginEnhancements,
    visual: VisualTransform,
    photo_background: PhotoBackground,
    /// Global subtitle scale that must be re-applied after mpv's per-file
    /// subtitle defaults run. `sub-pos` already lives in `PlaybackState`.
    subtitle_scale: f64,
    /// Preserves initial pause in `Session::new_headless(true)` integration tests.
    start_paused: bool,
    /// Repaired copies of legacy local subtitles that mpv's ASS probe rejects.
    subtitle_repair: subtitle_repair::SubtitleRepairStaging,
}

impl Session {
    pub fn new() -> Result<Self> {
        Self::from_mpv(backend::create()?, false)
    }

    /// Creates a headless playback session (`vo=null`, `ao=null`) for integration tests.
    pub fn new_headless(paused: bool) -> Result<Self> {
        let mut session = Self::from_mpv(backend::create_headless(paused)?, paused)?;
        session.machine.state.paused = paused;
        Ok(session)
    }

    fn from_mpv(mpv: Arc<Mpv>, start_paused: bool) -> Result<Self> {
        let mpv_has_zlib = backend::mpv_supports_zlib(&mpv);
        if !mpv_has_zlib {
            log::info!(
                "libmpv lacks native zlib support; Matroska playback will fall back to lavf demuxer"
            );
        }
        let video_recovery = VideoRecoveryHandle::new(mpv.clone());
        let (event_pump, event_rx) =
            backend::spawn_event_pump(mpv.clone(), video_recovery.clone())?;
        let receipts = CommandReceipts::new();
        Ok(Self {
            mpv,
            mpv_has_zlib,
            event_pump,
            analysis_mode: AudioAnalysisMode::Off,
            next_analysis_id: audio::OBSERVER_BASE,
            event_rx: RefCell::new(Some(event_rx)),
            machine: PlayerMachine::new(receipts.clone()),
            enhancements: PluginEnhancements::new(receipts.clone()),
            receipts,
            adjustments: AdjustmentReceipts::default(),
            relay_budget: relay::RelayWorkerBudget::default(),
            video_recovery,
            visual: VisualTransform::default(),
            photo_background: PhotoBackground::default(),
            subtitle_scale: DEFAULT_SUB_SCALE,
            start_paused,
            subtitle_repair: subtitle_repair::SubtitleRepairStaging::default(),
        })
    }

    #[allow(clippy::disallowed_methods)]
    pub fn render_handle(&self) -> RenderHandle {
        RenderHandle::new(self.mpv.clone())
    }

    #[allow(clippy::disallowed_methods)]
    pub fn video_recovery(&self) -> VideoRecoveryHandle {
        self.video_recovery.clone()
    }

    /// Takes the session's single event receiver.
    pub fn events(&self) -> Option<UnboundedReceiver<SessionUpdate>> {
        self.event_rx.borrow_mut().take()
    }

    pub fn state(&self) -> &PlaybackState {
        &self.machine.state
    }

    /// Cached mpv seekability. No synchronous property lookup on the UI thread.
    pub fn seekable(&self) -> Option<bool> {
        self.machine.seekable()
    }

    pub fn is_loaded(&self) -> bool {
        self.machine.is_loaded()
    }

    pub fn current(&self) -> Option<&Path> {
        self.machine.current_path()
    }

    pub fn current_uri(&self) -> Option<&str> {
        self.machine.current_uri()
    }

    pub fn current_media_uri(&self) -> Option<MediaUri> {
        self.machine.current_media_uri()
    }

    pub fn current_title(&self) -> Option<&str> {
        self.machine.current_title()
    }

    pub fn set_private_identity(&mut self, private: bool) {
        self.machine.set_private_identity(private);
    }

    pub fn may_share_current_identity(&self) -> bool {
        !self.machine.private_identity()
            && self
                .current_media_uri()
                .is_some_and(|u| u.may_share_identity())
    }

    pub fn kind(&self) -> Option<Kind> {
        self.machine.kind()
    }

    pub fn is_failed(&self) -> bool {
        self.machine.source.is_failed()
    }

    pub fn is_native_photo(&self) -> bool {
        matches!(self.machine.source, MediaSourceState::NativePhoto { .. })
    }

    pub fn photo_background(&self) -> PhotoBackground {
        self.photo_background
    }

    /// Seeds the initial photo canvas background from persisted settings before any
    /// media has been opened in this session.
    pub fn set_initial_photo_background(&mut self, background: PhotoBackground) {
        self.photo_background = background;
    }

    fn photo_load_options(&self, photo: Option<&Photo>) -> Vec<(&'static str, String)> {
        // A remote photo can be recognized before metadata is available.
        let mut opts = match photo {
            Some(photo) => photo.mpv_options(self.photo_background),
            None => self.photo_background.mpv_options(),
        };
        // Still photos presented by mpv may run CPU lavfi filters (EXIF/user
        // hflip/vflip, scale, sidedata, monitor LUT) either on load or after
        // the single frame is cached; zero-copy hardware surfaces (e.g. d3d11)
        // cannot enter lavfi and cause mpv to disable those filters.
        if self.machine.user_hwdec == Hwdec::AutoSafe {
            opts.push(("hwdec", "auto-copy".into()));
        }
        opts
    }

    /// Update a displayed photo without reopening it. File-local options are
    /// restored by mpv before the next load, including a transition to video.
    pub fn set_photo_background(&mut self, background: PhotoBackground) -> Result<()> {
        if self.kind() != Some(Kind::Photo) || !self.is_loaded() || self.is_failed() {
            return Err(anyhow!("photo is not ready"));
        }
        if background != self.photo_background && !self.is_native_photo() {
            for (key, value) in background.mpv_options() {
                self.mpv
                    .set_property_string_async(&format!("file-local-options/{key}"), &value)?;
            }
        }
        self.photo_background = background;
        Ok(())
    }

    /// Identity captured at open, including local photos presented by mpv.
    pub fn photo_version(&self) -> Option<&crate::photo::FileVersion> {
        self.machine.photo_meta()?.version()
    }

    /// Native decoders have already applied the file orientation.
    pub fn native_photo_rotation(&self) -> Option<u16> {
        self.is_native_photo().then_some(self.visual.extra_rotate)
    }

    pub(super) fn finish_transition_to_idle(&mut self, ended_now: bool) {
        self.set_audio_analysis_mode(AudioAnalysisMode::Off);
        self.machine.transition_to_idle(ended_now);
        self.event_pump.set_relay(Default::default());
        self.event_pump.set_scoped(scoped::empty_scoped());
        self.enhancements.timeline_owner = None;
        self.visual.reset_media();
    }

    pub fn stop(&mut self) -> Result<()> {
        if self.is_native_photo() {
            self.finish_transition_to_idle(false);
            return Ok(());
        }
        let ended_now = self.machine.state.ended
            || self
                .mpv
                .get_property_string("eof-reached")
                .is_ok_and(|s| s == "yes");
        self.execute(Command::ClearAbLoop)?;
        let stopped_lut = self.enhancements.monitor_lut.take();
        let loading_luts = std::mem::take(&mut self.enhancements.loading_luts);
        if stopped_lut.is_some() || !loading_luts.is_empty() {
            if matches!(self.kind(), Some(Kind::Video | Kind::Photo)) {
                Self::log_mpv_err(
                    "restore hwdec",
                    self.mpv
                        .command_async(&["set", "hwdec", self.machine.user_hwdec.mpv_value()]),
                );
            }
            Self::log_mpv_err("reset vf", self.mpv.command_async(&["set", "vf", ""]));
        }
        self.enhancements.tracks.stopping();
        let need_stop_receipt = stopped_lut.is_some()
            || !loading_luts.is_empty()
            || self.enhancements.tracks.has_retired_or_pending();
        if need_stop_receipt && let Ok(receipt) = self.receipts.next() {
            self.mpv.command_with_reply(receipt, &["stop"])?;
            if let Some(lut) = stopped_lut {
                self.enhancements.retired_luts.push((receipt, lut));
            }
            for lut in loading_luts {
                self.enhancements.retired_luts.push((receipt, lut));
            }
            if self.enhancements.tracks.has_retired_or_pending() {
                self.enhancements.tracks.track_stop(receipt);
            }
        } else {
            self.mpv.command_async(&["stop"])?;
            self.enhancements.tracks.clear();
        }
        self.finish_transition_to_idle(ended_now);
        Ok(())
    }

    /// User-initiated video/audio opens always start playing (unless constructed via
    /// `Session::new_headless(true)`), preventing mpv's global `pause` property from
    /// leaking across tracks. GPU-reset reloads pass `user_open = false` so they
    /// preserve the pre-reset pause state.
    pub(super) fn should_unpause_on_open(&self, kind: Kind, user_open: bool) -> bool {
        if !user_open {
            return false;
        }
        if !self.start_paused && matches!(kind, Kind::Video | Kind::Audio) {
            return true;
        }
        self.machine.known_eof()
            || self
                .mpv
                .get_property_string("eof-reached")
                .is_ok_and(|s| s == "yes")
    }

    fn prepare_enhancements_for_load(&mut self) {
        if let Some(old) = self.enhancements.monitor_lut.take() {
            self.enhancements.loading_luts.push(old);
        }
        self.enhancements.tracks.loading();
        self.enhancements.timeline_owner = None;
        self.visual.reset_media();
    }

    fn snapshot_failed_enhancements(&mut self) -> FailedEnhancements {
        let lut = self.enhancements.monitor_lut.as_ref().map(Arc::downgrade);
        let tracks = self.enhancements.tracks.snapshot_wanted_weak();
        let timeline = self.enhancements.timeline_owner.take().map(|owner| {
            let chapters = std::mem::take(&mut self.machine.state.chapters);
            (owner, chapters)
        });
        FailedEnhancements {
            lut,
            tracks,
            timeline,
        }
    }

    pub fn open(&mut self, prepared: Prepared, resume: f64) -> Result<PreparedDirectory> {
        let Prepared {
            directory: dir,
            target,
        } = prepared;
        match target {
            prepare::PreparedTarget::Local {
                path,
                photo,
                native_photo: true,
                ..
            } => {
                let size = photo
                    .as_ref()
                    .and_then(|p| p.size)
                    .ok_or_else(|| anyhow!("missing native photograph dimensions"))?;
                if !self.is_native_photo() && self.kind().is_some() {
                    self.stop()?;
                }
                self.enhancements.timeline_owner = None;
                self.visual.reset_media();
                self.machine.show_native_photo(
                    MediaIdentity {
                        uri: MediaUri::Local(path.clone()).to_uri_string(),
                        local_path: Some(path),
                        title: None,
                        private_identity: false,
                        kind: Kind::Photo,
                        photo,
                    },
                    size,
                );
                logging::event(
                    logging::EventLevel::Info,
                    "player",
                    "media_open",
                    json!({"source":"local", "kind":"Photo", "native":true, "is_live":false, "has_resume":false}),
                );
            }
            // A thumbnail IFD or an unsupported RAW plane must not be
            // mistaken for a successful open by an unrelated mpv decoder.
            prepare::PreparedTarget::Local { path, .. }
                if crate::photo::is_preview_format(&path) =>
            {
                return Err(anyhow!("no verified photo preview available").context(
                    UnreadablePhoto {
                        uri: MediaUri::Local(path),
                        directory: dir,
                    },
                ));
            }
            prepare::PreparedTarget::Local {
                path, kind, photo, ..
            } => self.load(&path, kind, photo, resume, true)?,
            prepare::PreparedTarget::ArchivePhoto {
                archive,
                entry,
                display_name,
                photo,
                native_photo: true,
                ..
            } => {
                let size = photo
                    .size
                    .ok_or_else(|| anyhow!("missing native photograph dimensions"))?;
                if !self.is_native_photo() && self.kind().is_some() {
                    self.stop()?;
                }
                self.enhancements.timeline_owner = None;
                self.visual.reset_media();
                self.machine.show_native_photo(
                    MediaIdentity {
                        uri: MediaUri::archive(archive, entry).to_uri_string(),
                        local_path: None,
                        title: Some(display_name),
                        private_identity: false,
                        kind: Kind::Photo,
                        photo: Some(photo),
                    },
                    size,
                );
                logging::event(
                    logging::EventLevel::Info,
                    "player",
                    "media_open",
                    json!({"source":"archive", "kind":"Photo", "native":true, "is_live":false, "has_resume":false}),
                );
            }
            // Archive photos are NEVER written to temp files or passed to libmpv.
            prepare::PreparedTarget::ArchivePhoto { archive, entry, .. } => {
                return Err(
                    anyhow!("unable to decode archive photo natively in memory").context(
                        UnreadablePhoto {
                            uri: MediaUri::archive(archive, entry),
                            directory: dir,
                        },
                    ),
                );
            }
            prepare::PreparedTarget::ArchiveMedia {
                archive,
                entry,
                display_name,
                kind,
                staging,
            } => {
                self.load_archive_staged(
                    MediaUri::archive(archive, entry),
                    display_name,
                    kind,
                    staging,
                    resume,
                    true,
                )?;
            }
            prepare::PreparedTarget::None => self.stop()?,
        }
        Ok(dir)
    }

    pub(super) fn load_archive_staged(
        &mut self,
        uri: MediaUri,
        title: String,
        kind: Kind,
        staging: Arc<ArchiveStaging>,
        resume: f64,
        user_open: bool,
    ) -> Result<()> {
        let staged_utf8 = match mpv_path(&staging.media_path) {
            Ok(utf8) => utf8.to_owned(),
            Err(err) => {
                staging.cleanup();
                return Err(err);
            }
        };
        let canonical_uri = uri.to_uri_string();
        let mut owned_opts: Vec<(&'static str, String)> = Vec::new();
        owned_opts.push(("autoload-files", "no".into()));
        if kind == Kind::Audio {
            owned_opts.push(("audio-display", "no".into()));
        }
        owned_opts.extend(
            backend::LOCAL_MEDIA_CACHE_OPTIONS
                .iter()
                .map(|&(k, v)| (k, v.to_owned())),
        );
        if resume.is_finite() && resume > 0. {
            owned_opts.push(("start", format!("+{resume:.3}")));
        }
        if !self.mpv_has_zlib && backend::is_matroska_path(&staging.media_path) {
            owned_opts.push(("demuxer", "lavf".into()));
        }

        let unpause = self.should_unpause_on_open(kind, user_open);
        if let Err(err) = self.reset_backend_for_load() {
            staging.cleanup();
            return Err(err);
        }
        owned_opts.push(("loop-file", self.machine.loop_value(false).into()));
        let opt_refs: Vec<(&str, &str)> =
            owned_opts.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let previous_relay = self.event_pump.set_relay(Default::default());
        let previous_scoped = self.event_pump.set_scoped(scoped::empty_scoped());
        let entry_id = match self
            .mpv
            .loadfile_with_options(&staged_utf8, "replace", &opt_refs)
        {
            Ok(id) => id,
            Err(err) => {
                self.event_pump.set_relay(previous_relay);
                self.event_pump.set_scoped(previous_scoped);
                staging.cleanup();
                return Err(err.into());
            }
        };
        let pending_subs = staging.subtitles.clone();
        self.prepare_enhancements_for_load();
        let ops = self.machine.begin_load(
            entry_id,
            MediaIdentity {
                local_path: None,
                uri: canonical_uri,
                title: Some(title),
                private_identity: false,
                kind,
                photo: None,
            },
            false,
            OpeningTransport::ArchiveStaged {
                staging,
                pending_subs,
            },
            unpause,
        );
        let _ = self.run_ops(ops);
        logging::event(
            logging::EventLevel::Info,
            "player",
            "media_open",
            json!({
                "source": "archive",
                "kind": format!("{kind:?}"),
                "is_live": false,
                "has_resume": resume > 0.,
            }),
        );
        Ok(())
    }

    /// Opens HTTP(S) media through a cancellable, source-scoped relay.
    pub fn open_remote(
        &mut self,
        req: RemoteMediaRequest,
        settings: &Settings,
        resume: f64,
    ) -> Result<()> {
        self.load_remote(
            req,
            settings,
            if settings.resume_playback { resume } else { 0. },
            true,
        )
    }

    pub(super) fn load_remote(
        &mut self,
        req: RemoteMediaRequest,
        settings: &Settings,
        resume: f64,
        user_open: bool,
    ) -> Result<()> {
        let saved_remote = req.clone();
        let main_url = validate_stream_url(&req.playback_url)?;
        let clean_headers = origin_headers(&main_url, &req.headers)?;
        let relay =
            PlaybackRelay::start_with_budget(main_url.clone(), clean_headers, &self.relay_budget)?;
        let playback_url = relay.url(&main_url)?;
        let mut owned_opts: Vec<(&'static str, String)> = Vec::new();
        owned_opts.push(("autoload-files", "no".into()));
        owned_opts.push(("stream-lavf-o", "reconnect_on_http_error=503".into()));
        if req.kind == Kind::Photo {
            owned_opts.extend(self.photo_load_options(req.photo.as_ref()));
        } else {
            if req.kind == Kind::Audio {
                // Iris renders embedded cover art in the GPUI audio card; skip mpv's attached_pic VO.
                owned_opts.push(("audio-display", "no".into()));
            }
            if !req.is_live
                && matches!(req.kind, Kind::Video | Kind::Audio)
                && resume.is_finite()
                && resume > 0.
            {
                owned_opts.push(("start", format!("+{resume:.3}")));
            }
        }
        if !self.mpv_has_zlib
            && req.photo.is_none()
            && matches!(req.kind, Kind::Video | Kind::Audio)
            && backend::is_matroska_remote(&main_url, &req.title)
        {
            owned_opts.push(("demuxer", "lavf".into()));
        }

        let mut pending_subs = Vec::new();
        for sub in req.subtitles {
            match sub {
                RemoteSubtitle::Url(raw_sub) => {
                    let sub_url = validate_stream_url(&raw_sub)?;
                    pending_subs.push(relay.subtitle_url(&sub_url)?);
                }
                RemoteSubtitle::InlineText(text) => {
                    pending_subs.push(format!("memory://{}", model::subtitle_text(&text)?));
                }
            }
        }

        let unpause = self.should_unpause_on_open(req.kind, user_open);
        self.reset_backend_for_load()?;
        self.machine.on_eof = settings.on_eof;
        owned_opts.push(("loop-file", self.machine.loop_value(req.is_live).into()));
        let opt_refs: Vec<_> = owned_opts.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let previous = self.event_pump.set_relay(Arc::downgrade(&relay.service()));
        let previous_scoped = self.event_pump.set_scoped(scoped::empty_scoped());
        let entry_id = match self
            .mpv
            .loadfile_with_options(&playback_url, "replace", &opt_refs)
        {
            Ok(id) => id,
            Err(err) => {
                self.event_pump.set_relay(previous);
                self.event_pump.set_scoped(previous_scoped);
                return Err(err.into());
            }
        };
        self.prepare_enhancements_for_load();
        let ops = self.machine.begin_load(
            entry_id,
            MediaIdentity {
                local_path: None,
                uri: req.uri.to_uri_string(),
                title: Some(req.title),
                private_identity: false,
                kind: req.kind,
                photo: req.photo,
            },
            req.is_live,
            OpeningTransport::DirectRemote {
                relay,
                last_remote: Box::new(saved_remote),
                pending_subs,
            },
            unpause,
        );
        let _ = self.run_ops(ops);
        logging::event(
            logging::EventLevel::Info,
            "player",
            "media_open",
            json!({
                "source": "remote",
                "kind": format!("{:?}", req.kind),
                "host": logging::url_host(main_url.as_str()),
                "is_live": req.is_live,
                "has_resume": resume > 0.,
            }),
        );
        Ok(())
    }

    pub(super) fn load(
        &mut self,
        path: &Path,
        kind: Option<Kind>,
        photo: Option<Photo>,
        resume: f64,
        user_open: bool,
    ) -> Result<()> {
        let mpv_path = mpv_path(path)?;
        let canonical_uri = MediaUri::Local(path.to_path_buf()).to_uri_string();
        let kind = kind.unwrap_or(Kind::Video);
        let mut owned_opts: Vec<(&'static str, String)> = Vec::new();
        if kind == Kind::Photo {
            owned_opts.extend(self.photo_load_options(photo.as_ref()));
        } else if matches!(kind, Kind::Video | Kind::Audio) {
            owned_opts.extend(
                backend::LOCAL_MEDIA_CACHE_OPTIONS
                    .iter()
                    .map(|&(k, v)| (k, v.to_owned())),
            );
            if kind == Kind::Audio {
                // Iris renders embedded cover art in the GPUI audio card; skip mpv's attached_pic VO.
                owned_opts.push(("audio-display", "no".into()));
            }
            if resume.is_finite() && resume > 0. {
                owned_opts.push(("start", format!("{resume:.3}")));
            }
        }
        if !self.mpv_has_zlib
            && photo.is_none()
            && matches!(kind, Kind::Video | Kind::Audio)
            && backend::is_matroska_path(path)
        {
            owned_opts.push(("demuxer", "lavf".into()));
        }

        // Replacing a local still before its first frame cannot depend on
        // its playback ending. Reading eof-reached here can block the UI on
        // the decoder's core lock. Keep any EOF pause we already observed.
        let unpause = if kind == Kind::Photo && self.machine.opening_local_photo() {
            user_open && self.machine.known_eof()
        } else {
            self.should_unpause_on_open(kind, user_open)
        };
        self.reset_backend_for_load()?;
        owned_opts.push(("loop-file", self.machine.loop_value(false).into()));
        let opt_refs: Vec<(&str, &str)> =
            owned_opts.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let previous_relay = self.event_pump.set_relay(Default::default());
        let previous_scoped = self.event_pump.set_scoped(scoped::empty_scoped());
        let entry_id = match self
            .mpv
            .loadfile_with_options(mpv_path, "replace", &opt_refs)
        {
            Ok(id) => id,
            Err(err) => {
                self.event_pump.set_relay(previous_relay);
                self.event_pump.set_scoped(previous_scoped);
                return Err(err.into());
            }
        };
        self.prepare_enhancements_for_load();
        let ops = self.machine.begin_load(
            entry_id,
            MediaIdentity {
                local_path: Some(path.to_path_buf()),
                uri: canonical_uri,
                title: None,
                private_identity: false,
                kind,
                photo,
            },
            false,
            OpeningTransport::Local,
            unpause,
        );
        let _ = self.run_ops(ops);
        logging::event(
            logging::EventLevel::Info,
            "player",
            "media_open",
            json!({
                "source": "local",
                "kind": format!("{kind:?}"),
                "is_live": false,
                "has_resume": resume > 0.,
            }),
        );
        Ok(())
    }

    pub fn progress(&self) -> Option<(&Path, f64, f64, bool)> {
        let path = self.current()?;
        (matches!(self.kind(), Some(Kind::Video | Kind::Audio)) && self.is_loaded()).then_some((
            path,
            self.machine.state.time_pos,
            self.machine.state.duration,
            self.machine.state.ended,
        ))
    }

    pub fn uri_progress(&self) -> Option<(&str, f64, f64, bool)> {
        let uri = self.current_uri()?;
        (!self.machine.private_identity()
            && !self.machine.state.is_live
            && matches!(self.kind(), Some(Kind::Video | Kind::Audio))
            && self.is_loaded())
        .then_some((
            uri,
            self.machine.state.time_pos,
            self.machine.state.duration,
            self.machine.state.ended,
        ))
    }

    /// Applies current-playback and session-wide events, returning the event
    /// only when the UI should act on it.
    pub fn apply_update<'a>(&mut self, update: &'a SessionUpdate) -> Option<&'a SessionEvent> {
        // Property observations can lag behind repeated key presses. A receipt
        // for the latest submission lets the next native change through even
        // when mpv coalesces changes back to the original value.
        let pending = &mut self.adjustments;
        match &update.event {
            SessionEvent::SubtitleTrack(_) if pending.primary_track.is_some() => return None,
            SessionEvent::SecondarySubtitleTrack(_) if pending.secondary_track.is_some() => {
                return None;
            }
            SessionEvent::Speed(_) if pending.speed.is_some() => return None,
            SessionEvent::SubDelay(_) if pending.sub_delay.is_some() => return None,
            SessionEvent::AudioDelay(_) if pending.audio_delay.is_some() => return None,
            SessionEvent::CommandReply { id, .. } => {
                for slot in [
                    &mut pending.primary_track,
                    &mut pending.secondary_track,
                    &mut pending.speed,
                    &mut pending.sub_delay,
                    &mut pending.audio_delay,
                ] {
                    if *slot == Some(*id) {
                        *slot = None;
                        return None;
                    }
                }
            }
            SessionEvent::QueueOverflow => *pending = AdjustmentReceipts::default(),
            _ => {}
        }
        let event = self.machine.current_event(update)?;
        self.apply(event);
        Some(event)
    }

    pub fn flush_deferred(&mut self) {
        let ops = self.machine.take_deferred_refresh_ops();
        let _ = self.run_ops(ops);
    }

    /// Requests a tracked asynchronous `screenshot-to-file` command and returns
    /// its mpv command receipt identifier. Completion is reported via
    /// [`Self::take_completed_screenshots`] once mpv delivers `CommandReply`.
    pub fn request_screenshot(&mut self, path: std::path::PathBuf, with_subs: bool) -> Result<u64> {
        self.execute(Command::Screenshot { path, with_subs })?;
        self.machine
            .take_last_screenshot_receipt()
            .ok_or_else(|| anyhow!("screenshot command did not produce a receipt"))
    }

    /// Drains all completed mpv screenshot commands observed during recent
    /// [`Self::apply_update`] / [`Self::apply`] calls.
    pub fn take_completed_screenshots(&mut self) -> Vec<ScreenshotCompletion> {
        self.machine.take_completed_screenshots()
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub fn debug_property(&self, name: &str) -> Result<String> {
        Ok(self.mpv.get_property_string(name)?)
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub fn debug_command(&self, args: &[&str]) -> Result<()> {
        Ok(self.mpv.command(args)?)
    }

    pub fn shutdown(&self) {
        self.machine.source.stop_active_transports();
        self.event_pump.stop(&self.mpv);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
impl Session {
    fn begin_test_video(
        &mut self,
        id: i64,
        uri: &str,
        unpause_after_eof: bool,
    ) -> Vec<machine::MpvOp> {
        self.machine.begin_load(
            id,
            MediaIdentity {
                local_path: None,
                uri: uri.into(),
                title: None,
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::Local,
            unpause_after_eof,
        )
    }

    fn drain_test_events(&mut self, events: &mut UnboundedReceiver<SessionUpdate>) {
        while let Ok(update) = events.try_recv() {
            self.apply_update(&update);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::library::Kind;
    use crate::media_uri::MediaUri;

    use super::machine::{LoadedTransport, MediaIdentity, MpvOp, OpeningTransport};
    use super::{
        MediaSourceState, PlaybackRelay, RemoteMediaRequest, Session, SessionEvent, SessionUpdate,
    };

    #[test]
    fn speed_and_delay_repeats_ignore_stale_observations_until_their_own_reply() {
        use super::Command;

        fn accepts(session: &mut Session, event: SessionEvent) -> bool {
            session
                .apply_update(&SessionUpdate {
                    playlist_entry_id: None,
                    event,
                })
                .is_some()
        }

        let mut session = Session::new_headless(true).unwrap();
        session.execute(Command::SetSpeed(1.01)).unwrap();
        let old = session.adjustments.speed.unwrap();
        session.execute(Command::SetSpeed(1.02)).unwrap();
        session.execute(Command::SetSubDelay(0.2)).unwrap();
        session.execute(Command::SetAudioDelay(0.1)).unwrap();
        accepts(
            &mut session,
            SessionEvent::CommandReply { id: old, error: 0 },
        );

        for (id, observation) in [
            (session.adjustments.speed, SessionEvent::Speed(1.01)),
            (session.adjustments.sub_delay, SessionEvent::SubDelay(0.1)),
            (
                session.adjustments.audio_delay,
                SessionEvent::AudioDelay(0.05),
            ),
        ] {
            assert!(!accepts(&mut session, observation.clone()));
            let reply = SessionEvent::CommandReply {
                id: id.unwrap(),
                error: 0,
            };
            assert!(!accepts(&mut session, reply));
            assert!(accepts(&mut session, observation));
        }
        assert_eq!(session.state().speed, 1.01);
        assert_eq!(session.state().sub_delay, 0.1);
        assert_eq!(session.state().audio_delay, 0.05);
    }

    #[test]
    fn stale_playback_updates_do_not_change_state_or_consume_subtitles() {
        let mut session = Session::new().unwrap();
        let url = url::Url::parse("https://example.invalid/video.mp4").unwrap();
        let relay = PlaybackRelay::start(url, BTreeMap::new()).unwrap();
        session.machine.begin_load(
            2,
            MediaIdentity {
                local_path: None,
                uri: "https://example.invalid/video.mp4".into(),
                title: Some("video.mp4".into()),
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::DirectRemote {
                relay,
                last_remote: Box::new(RemoteMediaRequest {
                    uri: MediaUri::HttpUrl("https://example.invalid/video.mp4".into()),
                    playback_url: "https://example.invalid/video.mp4".into(),
                    title: "video.mp4".into(),
                    kind: Kind::Video,
                    headers: BTreeMap::new(),
                    subtitles: Vec::new(),
                    is_live: false,
                    photo: None,
                }),
                pending_subs: vec!["memory://WEBVTT\n".into()],
            },
            false,
        );
        // The visual transform is maintained by Session before the pure reducer.
        // A stale update must be fenced before *either* state is changed.
        for update in [
            SessionUpdate {
                playlist_entry_id: Some(2),
                event: SessionEvent::Position(8.),
            },
            SessionUpdate {
                playlist_entry_id: Some(2),
                event: SessionEvent::SourceRotation(-90),
            },
            SessionUpdate {
                playlist_entry_id: None,
                event: SessionEvent::Volume(43.),
            },
        ] {
            assert_eq!(session.apply_update(&update), Some(&update.event));
        }
        for event in [
            SessionEvent::Position(99.),
            SessionEvent::SourceRotation(90),
            SessionEvent::Ended(true),
            SessionEvent::Loaded,
            SessionEvent::Error(-13),
        ] {
            assert!(
                session
                    .apply_update(&SessionUpdate {
                        playlist_entry_id: Some(1),
                        event
                    })
                    .is_none()
            );
        }
        assert!(!session.state().ended);
        assert!(!session.is_loaded());
        assert_eq!(session.state().time_pos, 8.);
        assert_eq!(session.visual.source_rotation, 270);
        assert_eq!(session.state().volume, 43.);
        assert!(matches!(
            &session.machine.source,
            MediaSourceState::Opening {
                transport: OpeningTransport::DirectRemote { pending_subs, .. },
                ..
            } if pending_subs.len() == 1
        ));
        let update = SessionUpdate {
            playlist_entry_id: Some(2),
            event: SessionEvent::Loaded,
        };
        assert!(matches!(
            session.apply_update(&update),
            Some(SessionEvent::Loaded)
        ));
        assert!(session.is_loaded());
        assert!(matches!(
            &session.machine.source,
            MediaSourceState::Loaded {
                transport: LoadedTransport::DirectRemote { .. },
                ..
            }
        ));
    }

    #[test]
    fn audio_device_list_is_published_as_an_event() {
        use std::time::{Duration, Instant};

        let session = Session::new().unwrap();
        session.mpv.set_property_string("ao", "null").unwrap();
        let mut events = session.events().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let devices = loop {
            assert!(Instant::now() < deadline, "no AudioDevices event");
            match events.try_recv() {
                Ok(update) => {
                    if let SessionEvent::AudioDevices(list) = &update.event {
                        // Global, like volume: delivered before any file is loaded.
                        assert_eq!(update.playlist_entry_id, None);
                        break list.clone();
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        assert!(!devices.is_empty());
        assert_eq!(devices, session.audio_devices());
        session.shutdown();
    }

    fn tiny_rgb_png() -> Vec<u8> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        STANDARD.decode(
            "iVBORw0KGgoAAAANSUhEUgAAABAAAAAKCAIAAAAy3EnLAAAAFElEQVR4nGOYkqhKEmIY1TA0NQAA/mKwQdkjVAAAAAAASUVORK5CYII=",
        ).unwrap()
    }

    #[test]
    fn photo_background_is_window_local_and_mpv_restores_video_options() {
        use crate::photo::PhotoBackground::{Checker, Dark, Light};
        use std::time::{Duration, Instant};

        let dir = crate::test_util::TestDir::new("photo-background");
        let path = dir.join("photo.png");
        std::fs::write(&path, tiny_rgb_png()).unwrap();
        let clip = dir.join("clip.y4m");
        let frames = format!("FRAME\n{}", "x".repeat(384)).repeat(10);
        std::fs::write(
            &clip,
            format!("YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{frames}"),
        )
        .unwrap();
        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        let mut ready = |s: &mut Session| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !s.is_loaded() {
                assert!(Instant::now() < deadline, "media did not load");
                if let Ok(update) = events.try_recv() {
                    s.apply_update(&update);
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };
        let options = |s: &Session| {
            [
                "background",
                "background-color",
                "background-tile-color-0",
                "background-tile-color-1",
            ]
            .map(|key| {
                s.mpv
                    .get_property_string(&format!("options/{key}"))
                    .unwrap()
            })
        };
        let defaults = options(&session);
        assert_eq!(session.photo_background(), Dark);
        let mut native = super::prepare(&path, None).unwrap();
        assert!(native.select_native_photo((16, 10)));
        session.open(native, 0.).unwrap();
        session.set_photo_background(Light).unwrap();
        assert_eq!(options(&session), defaults);
        session
            .open(super::prepare(&path, None).unwrap(), 0.)
            .unwrap();
        ready(&mut session);
        let light = options(&session);
        assert_eq!(light[0], "color");
        assert_ne!(light[1], defaults[1]);
        let entry = session.machine.source.entry_id();
        session.set_photo_background(Checker).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while options(&session)[0] != "tiles" {
            assert!(Instant::now() < deadline, "tiles did not apply");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.machine.source.entry_id(), entry);
        session
            .load(&clip, Some(Kind::Video), None, 0., true)
            .unwrap();
        ready(&mut session);
        assert!(session.set_photo_background(Dark).is_err());
        assert_eq!(options(&session), defaults);
        assert_eq!(session.photo_background(), Checker);
        assert_eq!(
            Session::new_headless(true).unwrap().photo_background(),
            Dark
        );
    }

    #[test]
    fn photo_restart_preserves_pause_across_same_size_replacements_until_eof() {
        use std::time::{Duration, Instant};

        let dir = crate::test_util::TestDir::new("photo-paused");
        // Solid 16 x 10 RGB PNG. Use the real libmpv event pump with a null output.
        let png = tiny_rgb_png();
        let mut session = Session::new().unwrap();
        session.mpv.set_property_string("vo", "null").unwrap();
        session.mpv.set_property_string("ao", "null").unwrap();
        session.mpv.set_property_string("pause", "yes").unwrap();
        let mut events = session.events().unwrap();
        for name in [
            "a.png",
            "b.png",
            "skipped.png",
            "c.png",
            "ended.png",
            "d.png",
        ] {
            let file = dir.join(name);
            std::fs::write(&file, &png).unwrap();
            session
                .open(super::prepare(&file, None).unwrap(), 0.)
                .unwrap();
            assert!(!session.is_loaded());
            let entry_id = session.machine.source.entry_id().unwrap();
            // Replace these entries before consuming their first frame.
            if name == "skipped.png" {
                continue;
            }
            if name == "ended.png" {
                session.apply_update(&SessionUpdate {
                    playlist_entry_id: Some(entry_id),
                    event: SessionEvent::Ended(true),
                });
                assert!(session.machine.known_eof());
                continue;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                assert!(Instant::now() < deadline, "{name} did not become ready");
                let Ok(update) = events.try_recv() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                if matches!(session.apply_update(&update), Some(SessionEvent::Loaded)) {
                    assert!(matches!(update.event, SessionEvent::PlaybackRestart));
                    assert_eq!(update.playlist_entry_id, Some(entry_id));
                    break;
                }
            }
            assert!(session.is_loaded());
            assert_eq!(
                session.mpv.get_property_string("pause").unwrap(),
                if name == "d.png" { "no" } else { "yes" },
                "{name}"
            );
            assert_eq!(session.state().video_size, (16, 10));
        }
        session.shutdown();
    }

    #[test]
    fn photo_overflow_waits_for_scoped_restart_or_fails_at_barrier() {
        use std::time::{Duration, Instant};

        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        let dir = crate::test_util::TestDir::new("photo-overflow");
        for (name, drop_restart) in [("ok.png", false), ("lost.png", true)] {
            let path = dir.join(name);
            std::fs::write(&path, tiny_rgb_png()).unwrap();
            session
                .open(super::prepare(&path, None).unwrap(), 0.)
                .unwrap();
            let id = session.machine.source.entry_id().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            // Hold the actual restart back while mpv already has dimensions.
            let restart = loop {
                assert!(Instant::now() < deadline, "missing photo restart");
                let Ok(update) = events.try_recv() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                if update.playlist_entry_id == Some(id)
                    && matches!(update.event, SessionEvent::PlaybackRestart)
                {
                    break update;
                }
                session.apply_update(&update);
            };
            assert_eq!(
                session.mpv.get_property_f64("video-out-params/dw").unwrap(),
                16.
            );
            session.apply_update(&SessionUpdate {
                playlist_entry_id: None,
                event: SessionEvent::QueueOverflow,
            });
            assert!(session.machine.opening_local_photo());
            assert!(
                session
                    .apply_update(&SessionUpdate {
                        playlist_entry_id: Some(id - 1),
                        event: SessionEvent::PlaybackRestart,
                    })
                    .is_none()
            );
            let MediaSourceState::Opening {
                photo_restart_barrier: Some(barrier),
                ..
            } = session.machine.source
            else {
                panic!("missing photo recovery barrier");
            };
            if !drop_restart {
                assert_eq!(session.apply_update(&restart), Some(&SessionEvent::Loaded));
            }
            loop {
                assert!(Instant::now() < deadline, "missing photo recovery reply");
                let Ok(update) = events.try_recv() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                if matches!(update.event, SessionEvent::CommandReply { id, .. } if id == barrier) {
                    let result = session.apply_update(&update);
                    assert_eq!(matches!(result, Some(SessionEvent::Error(_))), drop_restart);
                    break;
                }
            }
            assert!(session.apply_update(&restart).is_none());
            assert_eq!(session.is_loaded(), !drop_restart);
            assert_eq!(session.is_failed(), drop_restart);
        }
        session.shutdown();
    }

    #[test]
    fn switching_between_same_resolution_videos_preserves_video_size() {
        use std::time::{Duration, Instant};

        let mut session = Session::new().unwrap();
        session.mpv.set_property_string("vo", "null").unwrap();
        session.mpv.set_property_string("ao", "null").unwrap();
        let mut events = session.events().unwrap();
        let clip = format!(
            "memory://YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
            format!("FRAME\n{}", "x".repeat(384)).repeat(30)
        );
        for _ in 0..2 {
            let entry_id = session
                .mpv
                .loadfile_with_options(&clip, "replace", &[("pause", "yes")])
                .unwrap();
            session.prepare_enhancements_for_load();
            session.begin_test_video(entry_id, "memory://clip", false);
            // `video-params` can arrive after `file-loaded`, so wait for both. A reload that
            // dropped the size never gets it back: mpv does not resend unchanged params.
            let deadline = Instant::now() + Duration::from_secs(5);
            while !session.is_loaded() || session.state().video_size != (16, 16) {
                assert!(
                    Instant::now() < deadline,
                    "video load timed out with size {:?}",
                    session.state().video_size
                );
                match events.try_recv() {
                    Ok(update) => {
                        session.apply_update(&update);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
            assert_eq!(session.state().video_size, (16, 16));
            // Either notification must recover the whole current output, even
            // when its own queued value belongs to an earlier configuration.
            for axis in [SessionEvent::Width(1280), SessionEvent::Height(720)] {
                session.machine.state.video_size = (1920, 1080);
                session.apply_update(&SessionUpdate {
                    playlist_entry_id: Some(entry_id),
                    event: axis,
                });
                assert_eq!(session.state().video_size, (16, 16));
            }
        }
        session.shutdown();
    }

    #[test]
    fn queue_overflow_while_idle_or_failed_does_not_mark_session_loaded() {
        use std::time::{Duration, Instant};

        let mut session = Session::new_headless(true).unwrap();
        let clip = format!(
            "memory://YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
            format!("FRAME\n{}", "x".repeat(384)).repeat(30)
        );
        // Load directly into mpv so mpv still has a live `active_playlist_entry_id`,
        // while `session.machine.source` remains `Idle` (`entry_id() == None`).
        let active_id = session
            .mpv
            .loadfile_with_options(&clip, "replace", &[("pause", "yes")])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let duration = loop {
            if let Ok(duration) = session.mpv.get_property_f64("duration")
                && duration.is_finite()
                && duration > 0.
                && super::backend::active_playlist_entry_id(&session.mpv) == Some(active_id)
            {
                break duration;
            }
            assert!(Instant::now() < deadline, "mpv clip never loaded");
            std::thread::sleep(Duration::from_millis(10));
        };
        // The pump emits overflow without an ID. The adapter must compare the
        // current backend entry against the machine before copying properties.
        let overflow = SessionUpdate {
            playlist_entry_id: None,
            event: SessionEvent::QueueOverflow,
        };
        let begin = |session: &mut Session, id| {
            session.begin_test_video(id, "memory://clip", false);
        };

        assert!(matches!(session.machine.source, MediaSourceState::Idle));
        assert_eq!(session.apply_update(&overflow), Some(&overflow.event));
        assert_eq!(session.state().duration, 0.);
        assert!(
            !session.is_loaded(),
            "QueueOverflow in Idle must not mark session loaded"
        );

        begin(&mut session, active_id + 1);
        assert_eq!(session.apply_update(&overflow), Some(&overflow.event));
        assert_eq!(session.machine.source.entry_id(), Some(active_id + 1));
        assert_eq!(session.state().duration, 0.);
        assert!(!session.is_loaded());

        session.machine.transition_to_failed(Default::default(), 0);
        assert!(session.is_failed());
        assert_eq!(session.apply_update(&overflow), Some(&overflow.event));
        assert!(
            !session.is_loaded(),
            "QueueOverflow in Failed must not mark session loaded"
        );
        assert!(session.is_failed());

        // Lost FILE_LOADED: a matching entry must promote the opening session.
        begin(&mut session, active_id);
        assert_eq!(session.apply_update(&overflow), Some(&overflow.event));
        assert!(session.is_loaded());
        assert_eq!(session.state().duration, duration);
        let refresh = [
            MpvOp::RefreshTracks,
            MpvOp::RefreshChapters,
            MpvOp::RefreshTags,
        ];
        assert_eq!(session.machine.take_deferred_refresh_ops(), refresh);
        let late_load = SessionUpdate {
            playlist_entry_id: Some(active_id),
            event: SessionEvent::Loaded,
        };
        assert!(session.apply_update(&late_load).is_none());
        assert!(session.machine.take_deferred_refresh_ops().is_empty());
        // An overflow while loaded must refresh tracks and chapters and revoke
        // the previous analysis grant even when the final aid is identical.
        let aid = session.state().audio.clone();
        let previous = session.state().audio_track_revision;
        session.machine.state.audio_parameters.sample_rate = Some(48000);
        session.set_audio_analysis_mode(super::AudioAnalysisMode::Levels);
        assert_eq!(session.apply_update(&overflow), Some(&overflow.event));
        assert_eq!(session.state().audio, aid);
        assert_ne!(session.state().audio_track_revision, previous);
        assert_eq!(session.state().audio_parameters.sample_rate, None);
        assert_eq!(session.analysis_mode, super::AudioAnalysisMode::Off);
        assert_eq!(session.machine.take_deferred_refresh_ops(), refresh);
        assert!(session.machine.take_deferred_refresh_ops().is_empty());
        session.shutdown();
    }

    #[test]
    fn photo_load_options_selects_auto_copy_only_when_auto_safe() {
        let mut session = Session::new_headless(true).unwrap();
        session.machine.user_hwdec = crate::settings::Hwdec::AutoSafe;
        let opts = session.photo_load_options(None);
        assert!(opts.iter().any(|(k, v)| *k == "hwdec" && v == "auto-copy"));

        session.machine.user_hwdec = crate::settings::Hwdec::Off;
        let opts_off = session.photo_load_options(None);
        assert!(!opts_off.iter().any(|(k, _)| *k == "hwdec"));
        session.shutdown();
    }

    #[test]
    fn headless_mpv_accepts_surround_channels_passthrough_downmix_and_gain() {
        use std::time::{Duration, Instant};

        use crate::settings::{AudioChannelsMode, AudioEqPreset, AudioPassthroughMode};

        let mut session = Session::new_headless(true).unwrap();
        let wait_prop = |s: &Session, prop: &str, expected: &str| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Ok(actual) = s.mpv.get_property_string(prop)
                    && actual == expected
                {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "mpv property {prop} did not become {expected:?} (last={:?})",
                    s.mpv.get_property_string(prop)
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        for mode in AudioChannelsMode::ALL {
            session
                .execute(super::Command::SetAudioChannels(mode))
                .unwrap();
            wait_prop(&session, "audio-channels", mode.mpv_value());
        }
        for mode in [
            AudioPassthroughMode::Ac3Dts,
            AudioPassthroughMode::All,
            AudioPassthroughMode::Off,
        ] {
            session
                .execute(super::Command::SetAudioPassthrough(mode))
                .unwrap();
            wait_prop(&session, "audio-spdif", mode.mpv_spdif());
        }
        session
            .execute(super::Command::SetAudioNormalizeDownmix(true))
            .unwrap();
        wait_prop(&session, "audio-normalize-downmix", "yes");
        session
            .execute(super::Command::SetAudioNormalizeDownmix(false))
            .unwrap();
        wait_prop(&session, "audio-normalize-downmix", "no");

        session
            .execute(super::Command::SetAudioDownmixLevels {
                center_db: 3.0,
                surround_db: -3.0,
                lfe_downmix: true,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let swr = session
                .mpv
                .get_property_string("audio-swresample-o")
                .unwrap_or_default();
            if swr.contains("center_mix_level=")
                && swr.contains("surround_mix_level=")
                && swr.contains("lfe_mix_level=0.7071")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "audio-swresample-o did not apply (last={swr:?})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        session
            .execute(super::Command::SetAudioDownmixLevels {
                center_db: 0.0,
                surround_db: 0.0,
                lfe_downmix: false,
            })
            .unwrap();
        wait_prop(&session, "audio-swresample-o", "");

        session
            .execute(super::Command::SetAudioEqPreset(AudioEqPreset::Voice))
            .unwrap();
        session
            .execute(super::Command::SetAudioGainDb(3.5))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let af = session.mpv.get_property_string("af").unwrap_or_default();
            if af.contains("highpass=f=100") && af.contains("volume=3.5dB") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "af did not contain both EQ and gain (last={af:?})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        session
            .execute(super::Command::SetAudioGainDb(0.0))
            .unwrap();
        session
            .execute(super::Command::SetAudioEqPreset(AudioEqPreset::Flat))
            .unwrap();
        wait_prop(&session, "af", "");
        session.shutdown();
    }
}
