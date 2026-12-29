//! Pure, `libmpv`-free playback state machine (`PlayerMachine`), `MediaSourceState`
//! lifecycle variants, `MpvOp` effect descriptors, and event-batch coalescing.
//!
//! Illegal state combinations (e.g. `pending_subs` after `Loaded`, `in_flight_adds`
//! outside `Loaded` `PluginScoped`, `deferred_local_subs` when `Idle`/`Opening`, or
//! `error_*` recovery snapshots outside `Failed`) are unrepresentable by construction.

mod reduce;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use crate::archive::{ArchiveStaging, StagedSubtitle};
use crate::library::Kind;
use crate::media_uri::MediaUri;
use crate::photo::Photo;
use crate::settings::{Hwdec, OnEof};

use super::CommandReceipts;
use super::MonitorLutFilter;
use super::enhance::ExternalTrack;
use super::model::{
    AspectMode, Chapter, PlaybackState, RemoteMediaRequest, ScreenshotCompletion, SubtitleSlot,
    Track,
};
use super::relay::PlaybackRelay;
use super::scoped::{ScopedAttachment, ScopedPlayback, ScopedStream};

pub use reduce::coalesce_updates;

/// Maximum number of concurrent in-flight mpv `screenshot-to-file` commands tracked per session.
pub(in crate::player) const MAX_PENDING_SCREENSHOTS: usize = 32;

/// In-flight mpv `screenshot-to-file` command awaiting `MPV_EVENT_COMMAND_REPLY`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::player) struct PendingScreenshot {
    pub id: u64,
    pub path: PathBuf,
    /// Set when `QueueOverflow` rebinds this entry to a trailing `ignore` barrier receipt.
    pub barrier_receipt: Option<u64>,
}

/// Declarative mpv side effect emitted by [`PlayerMachine`] transitions and
/// executed by the thin `Mpv` adapter on `Session`.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::player) enum MpvOp {
    CommandAsync(Vec<String>),
    CommandWithReply {
        receipt: u64,
        args: Vec<String>,
    },
    ScreenshotWithReply {
        receipt: u64,
        path: String,
        flags: &'static str,
    },
    AddLocalSubtitle {
        path: String,
        mode: &'static str,
    },
    SetPropertyString {
        name: String,
        value: String,
    },
    /// Publish the new cached speed only once mpv accepts the submission.
    SetSpeed(f64),
    SetSubtitleTrack(SubtitleSlot, Option<i64>),
    SetPropertyF64Async {
        name: String,
        value: f64,
    },
    RestoreAttachmentPolicy,
    DisableHlsPolicy,
    SyncVideoSize,
    SyncVideoParams,
    QueryDurationIfMissing,
    RefreshTracks,
    RefreshChapters,
    RefreshTags,
    InstallTimelineOwner(String),
    LogLoaded,
    LogError(i32),
}

impl MpvOp {
    pub(in crate::player) fn cmd_async(args: &[&str]) -> Self {
        Self::CommandAsync(args.iter().map(|s| (*s).to_owned()).collect())
    }

    // Transport submissions attach a receipt to the final CommandAsync, including "set".
    fn set_async(name: &str, value: &str) -> Self {
        Self::cmd_async(&["set", name, value])
    }

    fn set_flag_async(name: &str, enabled: bool) -> Self {
        Self::set_async(name, if enabled { "yes" } else { "no" })
    }

    fn set_f64_async(name: &str, value: f64) -> Self {
        Self::SetPropertyF64Async {
            name: name.into(),
            value,
        }
    }

    pub(in crate::player) fn cmd_reply(receipt: u64, args: &[&str]) -> Self {
        Self::CommandWithReply {
            receipt,
            args: args.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

/// Canonical identity of an opening, loaded, or failed media item.
#[derive(Clone)]
pub(in crate::player) struct MediaIdentity {
    pub local_path: Option<PathBuf>,
    pub uri: String,
    pub title: Option<String>,
    pub private_identity: bool,
    pub kind: Kind,
    pub photo: Option<Photo>,
}

/// Transport owned until the current entry is ready. Local photos wait
/// for the first playback restart, other media use file loaded.
pub(in crate::player) enum OpeningTransport {
    Local,
    ArchiveStaged {
        staging: Arc<ArchiveStaging>,
        pending_subs: Vec<StagedSubtitle>,
    },
    DirectRemote {
        relay: PlaybackRelay,
        last_remote: Box<RemoteMediaRequest>,
        pending_subs: Vec<String>,
    },
    PluginScoped {
        playback: Arc<ScopedPlayback>,
        pending_tracks: Vec<ScopedAttachment>,
        pending_chapters: Option<(String, Arc<[Chapter]>)>,
    },
}

/// Transport owned once the entry is ready and initial tracks were dispatched.
pub(in crate::player) enum LoadedTransport {
    Local,
    ArchiveStaged {
        staging: Arc<ArchiveStaging>,
    },
    DirectRemote {
        relay: PlaybackRelay,
        last_remote: Box<RemoteMediaRequest>,
    },
    PluginScoped {
        playback: Arc<ScopedPlayback>,
        in_flight_adds: BTreeSet<u64>,
    },
}

/// Recoverable transport retained after `EndReason::Error` or idle queue overflow.
pub(in crate::player) enum FailedTransport {
    Local,
    ArchiveStaged,
    StoppedRemote {
        last_remote: Box<RemoteMediaRequest>,
    },
    PluginScoped {
        playback: Arc<ScopedPlayback>,
    },
}

/// Weak/value snapshots of plugin enhancements captured on playback failure so a
/// subsequent GPU-reset recovery can restore them if still live.
#[derive(Default)]
pub(in crate::player) struct FailedEnhancements {
    pub lut: Option<Weak<dyn MonitorLutFilter>>,
    pub tracks: Vec<Weak<dyn ExternalTrack>>,
    pub timeline: Option<(String, Arc<[Chapter]>)>,
}

/// Pre-failure playback parameters preserved inside [`MediaSourceState::Failed`]
/// so GPU-reset recovery can restore user transforms and position while the live
/// [`PlaybackState`] is cleanly reset.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::player) struct FailedRecovery {
    pub time_pos: f64,
    pub is_live: bool,
    pub loop_file: bool,
    pub ab_start: Option<f64>,
    pub ab_end: Option<f64>,
    pub hflip: bool,
    pub vflip: bool,
    pub extra_rotate: u16,
    pub aspect: AspectMode,
    pub sub_delay: f64,
    pub audio_delay: f64,
}

/// Coalesced metadata refresh flags valid only while a medium is [`MediaSourceState::Loaded`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::player) struct DirtyFlags {
    pub tracks: bool,
    pub chapters: bool,
    pub tags: bool,
}

/// Explicit media session lifecycle state; eliminates loose boolean/Vec flags on `Session`.
#[derive(Default)]
pub(in crate::player) enum MediaSourceState {
    #[default]
    Idle,
    /// A local still owned by the window compositor. It has no mpv entry.
    NativePhoto { identity: MediaIdentity },
    Opening {
        entry_id: i64,
        identity: MediaIdentity,
        transport: OpeningTransport,
        /// A trailing command reply fences a possibly lost photo restart.
        /// Dropped with this opening on replacement, failure, or success.
        photo_restart_barrier: Option<u64>,
        reattach_on_load: Vec<Arc<dyn ExternalTrack>>,
    },
    Loaded {
        entry_id: i64,
        identity: MediaIdentity,
        transport: LoadedTransport,
        /// Validated UTF-8 local subtitle attachments waiting for in-flight async track adds.
        deferred_local_subs: Vec<PendingExternalSubtitle>,
        dirty: DirtyFlags,
    },
    Failed {
        identity: MediaIdentity,
        transport: FailedTransport,
        enhancements: FailedEnhancements,
        recovery: FailedRecovery,
    },
}

impl MediaSourceState {
    pub fn is_loaded(&self) -> bool {
        matches!(self, Self::Loaded { .. } | Self::NativePhoto { .. })
    }

    pub fn entry_id(&self) -> Option<i64> {
        match self {
            Self::Opening { entry_id, .. } | Self::Loaded { entry_id, .. } => Some(*entry_id),
            Self::Idle | Self::NativePhoto { .. } | Self::Failed { .. } => None,
        }
    }

    pub fn identity(&self) -> Option<&MediaIdentity> {
        match self {
            Self::Opening { identity, .. }
            | Self::NativePhoto { identity, .. }
            | Self::Loaded { identity, .. }
            | Self::Failed { identity, .. } => Some(identity),
            Self::Idle => None,
        }
    }

    pub fn identity_mut(&mut self) -> Option<&mut MediaIdentity> {
        match self {
            Self::Opening { identity, .. }
            | Self::NativePhoto { identity, .. }
            | Self::Loaded { identity, .. }
            | Self::Failed { identity, .. } => Some(identity),
            Self::Idle => None,
        }
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    pub fn is_plugin_scoped(&self) -> bool {
        matches!(
            self,
            Self::Opening {
                transport: OpeningTransport::PluginScoped { .. },
                ..
            } | Self::Loaded {
                transport: LoadedTransport::PluginScoped { .. },
                ..
            } | Self::Failed {
                transport: FailedTransport::PluginScoped { .. },
                ..
            }
        )
    }

    pub fn scoped_playback(&self) -> Option<&Arc<ScopedPlayback>> {
        match self {
            Self::Opening {
                transport: OpeningTransport::PluginScoped { playback, .. },
                ..
            }
            | Self::Loaded {
                transport: LoadedTransport::PluginScoped { playback, .. },
                ..
            }
            | Self::Failed {
                transport: FailedTransport::PluginScoped { playback },
                ..
            } => Some(playback),
            _ => None,
        }
    }

    pub fn scoped_stream(&self) -> Option<Arc<dyn ScopedStream>> {
        self.scoped_playback().map(|p| Arc::clone(&p.stream))
    }

    pub fn archive_staging(&self) -> Option<&Arc<ArchiveStaging>> {
        match self {
            Self::Opening {
                transport: OpeningTransport::ArchiveStaged { staging, .. },
                ..
            }
            | Self::Loaded {
                transport: LoadedTransport::ArchiveStaged { staging },
                ..
            } => Some(staging),
            _ => None,
        }
    }

    pub fn has_in_flight_scoped_adds(&self) -> bool {
        matches!(
            self,
            Self::Loaded {
                transport: LoadedTransport::PluginScoped { in_flight_adds, .. },
                ..
            } if !in_flight_adds.is_empty()
        )
    }

    pub fn has_deferred_local_subs(&self) -> bool {
        matches!(
            self,
            Self::Loaded {
                deferred_local_subs,
                ..
            } if !deferred_local_subs.is_empty()
        )
    }

    fn mark_tracks_dirty(&mut self) {
        if let Self::Loaded { dirty, .. } = self {
            dirty.tracks = true;
        }
    }

    pub fn mark_chapters_dirty(&mut self) {
        if let Self::Loaded { dirty, .. } = self {
            dirty.chapters = true;
        }
    }

    pub fn stop_active_transports(&self) {
        match self {
            Self::Opening {
                transport: OpeningTransport::PluginScoped { playback, .. },
                ..
            }
            | Self::Loaded {
                transport: LoadedTransport::PluginScoped { playback, .. },
                ..
            }
            | Self::Failed {
                transport: FailedTransport::PluginScoped { playback },
                ..
            } => playback.stream.stop(),
            Self::Opening {
                transport: OpeningTransport::DirectRemote { relay, .. },
                ..
            }
            | Self::Loaded {
                transport: LoadedTransport::DirectRemote { relay, .. },
                ..
            } => relay.cancel(),
            Self::Opening {
                transport: OpeningTransport::ArchiveStaged { staging, .. },
                ..
            }
            | Self::Loaded {
                transport: LoadedTransport::ArchiveStaged { staging },
                ..
            } => staging.cleanup(),
            _ => {}
        }
    }
}

/// Context queried from `PluginEnhancements` during pure state-machine transitions.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::player) struct EnhancementView {
    pub has_pending_plugin_adds: bool,
    pub plugin_reply_done: bool,
    pub has_any_plugin_tracks: bool,
    pub has_timeline_owner: bool,
}

/// Pure playback state machine testable without `libmpv` or OS threads.
pub(in crate::player) struct PlayerMachine {
    pub state: PlaybackState,
    /// A partial native list cannot rule out an explicitly requested track id.
    pub tracks_complete: bool,
    /// Rows past the menu cap can still be selected or matched by external path.
    pub extra_tracks: Vec<Track>,
    /// Native slot of each visible chapter, in increasing order on filtered lists.
    /// Valid and plugin timelines need no extra allocation.
    pub native_chapter_slots: Vec<usize>,
    pub audio_filter: Option<super::audio::AnalysisFilter>,
    pub source: MediaSourceState,
    pub user_hwdec: Hwdec,
    pub on_eof: OnEof,
    eof_paused: bool,
    seekable: Option<bool>,
    subs_withheld: bool,
    receipts: CommandReceipts,
    pub(in crate::player) pending_screenshots: Vec<PendingScreenshot>,
    pub(in crate::player) last_screenshot_receipt: Option<u64>,
    pub(in crate::player) completed_screenshots: Vec<ScreenshotCompletion>,
    /// Files submitted since the last track list. Each slot has at most one
    /// selection, but superseded files still need to prevent duplicate adds.
    pub(in crate::player) pending_external_subtitles: Vec<PendingExternalSubtitle>,
}

/// A file waiting for submission or for its mpv id. A superseded selection
/// leaves the file attached and available in the track menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::player) struct PendingExternalSubtitle {
    pub utf8_path: String,
    pub slot: Option<SubtitleSlot>,
    /// A later visibility command can cancel showing the track without cancelling selection.
    pub show_on_select: bool,
}

impl PlayerMachine {
    pub fn new(receipts: CommandReceipts) -> Self {
        Self {
            state: PlaybackState::default(),
            tracks_complete: false,
            extra_tracks: Vec::new(),
            native_chapter_slots: Vec::new(),
            audio_filter: None,
            source: MediaSourceState::default(),
            user_hwdec: Hwdec::AutoSafe,
            on_eof: OnEof::Pause,
            eof_paused: false,
            seekable: None,
            subs_withheld: false,
            receipts,
            pending_screenshots: Vec::new(),
            last_screenshot_receipt: None,
            completed_screenshots: Vec::new(),
            pending_external_subtitles: Vec::new(),
        }
    }

    pub fn has_pending_screenshots(&self) -> bool {
        !self.pending_screenshots.is_empty()
    }

    pub(in crate::player) const fn subs_withheld(&self) -> bool {
        self.subs_withheld
    }

    pub fn rollback_pending_screenshot(&mut self, receipt: u64) {
        self.pending_screenshots.retain(|p| p.id != receipt);
        if self.last_screenshot_receipt == Some(receipt) {
            self.last_screenshot_receipt = None;
        }
    }

    pub fn take_last_screenshot_receipt(&mut self) -> Option<u64> {
        self.last_screenshot_receipt.take()
    }

    pub fn take_completed_screenshots(&mut self) -> Vec<ScreenshotCompletion> {
        std::mem::take(&mut self.completed_screenshots)
    }

    pub fn push_completed_screenshot(&mut self, completion: ScreenshotCompletion) {
        self.completed_screenshots.push(completion);
    }

    pub fn rebind_pending_screenshots_to_barrier(&mut self, barrier: u64) {
        for pending in &mut self.pending_screenshots {
            pending.barrier_receipt = Some(barrier);
        }
    }

    pub fn take_barrier_screenshots(&mut self, barrier: u64) -> Vec<PendingScreenshot> {
        let mut matched = Vec::new();
        let mut i = 0;
        while i < self.pending_screenshots.len() {
            if self.pending_screenshots[i].barrier_receipt == Some(barrier) {
                matched.push(self.pending_screenshots.remove(i));
            } else {
                i += 1;
            }
        }
        matched
    }

    pub fn fail_all_pending_screenshots(&mut self, error: i32) {
        for pending in self.pending_screenshots.drain(..) {
            self.completed_screenshots.push(ScreenshotCompletion {
                id: pending.id,
                path: pending.path,
                error: Some(error),
            });
        }
    }

    pub fn is_loaded(&self) -> bool {
        self.source.is_loaded()
    }

    pub fn eof_paused(&self) -> bool {
        self.eof_paused
    }

    pub fn set_eof_paused(&mut self, value: bool) {
        self.eof_paused = value;
    }

    pub fn seekable(&self) -> Option<bool> {
        self.seekable
    }

    /// Derives or clears `state.is_live` for loaded `DirectRemote` video/audio streams from
    /// mpv's observed `duration` and `seekable` properties, preserving explicit plugin-declared
    /// `is_live` on `PluginScoped` streams and leaving photos/local files untouched.
    pub(in crate::player) fn reconcile_direct_remote_live(&mut self) -> Vec<MpvOp> {
        let is_direct_av = matches!(
            &self.source,
            MediaSourceState::Loaded {
                identity,
                transport: LoadedTransport::DirectRemote { .. },
                ..
            } if matches!(identity.kind, Kind::Video | Kind::Audio)
        );
        if !is_direct_av {
            return Vec::new();
        }
        let has_duration = self.state.duration.is_finite() && self.state.duration > 0.;
        let derived = if has_duration {
            Some(false)
        } else {
            match self.seekable {
                Some(false) => Some(true),
                Some(true) => Some(false),
                None => None,
            }
        };
        let Some(next_live) = derived else {
            return Vec::new();
        };
        if self.state.is_live == next_live {
            return Vec::new();
        }
        self.state.is_live = next_live;
        self.state.loop_file = !next_live && self.on_eof.is_loop_file();
        vec![MpvOp::set_async("loop-file", self.loop_value(next_live))]
    }

    /// Applies queried `duration` / `seekable` properties (e.g. at `FileLoaded` or overflow
    /// resync) and reconciles `DirectRemote` live-stream state.
    pub(in crate::player) fn sync_queried_live_state(
        &mut self,
        duration: Option<f64>,
        seekable: Option<bool>,
    ) -> Vec<MpvOp> {
        if let Some(v) = duration
            && v.is_finite()
            && v > 0.
        {
            self.state.duration = v;
        }
        if let Some(v) = seekable {
            self.seekable = Some(v);
        }
        self.reconcile_direct_remote_live()
    }

    pub fn kind(&self) -> Option<Kind> {
        self.source.identity().map(|id| id.kind)
    }

    pub fn opening_local_photo(&self) -> bool {
        matches!(
            self.source,
            MediaSourceState::Opening {
                transport: OpeningTransport::Local,
                ..
            }
        ) && self.kind() == Some(Kind::Photo)
    }

    /// A local photo can only be promoted by its own restart. Fence the
    /// surviving events once per opening, even across repeated overflows.
    pub fn fence_photo_restart(&mut self) -> anyhow::Result<Vec<MpvOp>> {
        let MediaSourceState::Opening {
            photo_restart_barrier,
            ..
        } = &mut self.source
        else {
            return Ok(Vec::new());
        };
        if photo_restart_barrier.is_some() {
            return Ok(Vec::new());
        }
        let id = self.receipts.next()?;
        *photo_restart_barrier = Some(id);
        Ok(vec![MpvOp::cmd_reply(id, &["ignore"])])
    }

    pub fn known_eof(&self) -> bool {
        self.eof_paused || self.state.ended
    }

    pub fn photo_meta(&self) -> Option<&Photo> {
        self.source.identity().and_then(|id| id.photo.as_ref())
    }

    pub fn current_path(&self) -> Option<&Path> {
        self.source
            .identity()
            .and_then(|id| id.local_path.as_deref())
    }

    pub fn current_uri(&self) -> Option<&str> {
        self.source.identity().map(|id| id.uri.as_str())
    }

    pub fn current_title(&self) -> Option<&str> {
        self.source.identity().and_then(|id| id.title.as_deref())
    }

    pub fn private_identity(&self) -> bool {
        self.source.identity().is_some_and(|id| id.private_identity)
    }

    pub fn set_private_identity(&mut self, private: bool) {
        if let Some(identity) = self.source.identity_mut() {
            identity.private_identity = private;
        }
    }

    pub fn current_media_uri(&self) -> Option<MediaUri> {
        let id = self.source.identity()?;
        if !id.uri.is_empty() {
            Some(MediaUri::parse(&id.uri))
        } else {
            id.local_path.clone().map(MediaUri::Local)
        }
    }

    pub fn loop_value(&self, live: bool) -> &'static str {
        if !live && self.on_eof == OnEof::Loop {
            "inf"
        } else {
            "no"
        }
    }

    pub fn effective_hwdec_str(&self, has_monitor_lut: bool) -> &'static str {
        match self.user_hwdec {
            Hwdec::Off => "no",
            Hwdec::AutoSafe => {
                let kind = self.kind();
                if kind == Some(Kind::Photo)
                    || (kind == Some(Kind::Video)
                        && (self.state.hflip || self.state.vflip || has_monitor_lut))
                {
                    "auto-copy"
                } else {
                    "auto-safe"
                }
            }
        }
    }

    /// Installs a newly opened media item into [`MediaSourceState::Opening`], stopping
    /// any superseded transport (unless `PluginScoped` is reopening the exact same stream)
    /// and emitting post-EOF unpause if needed.
    pub fn begin_load(
        &mut self,
        entry_id: i64,
        identity: MediaIdentity,
        is_live: bool,
        transport: OpeningTransport,
        unpause_after_eof: bool,
    ) -> Vec<MpvOp> {
        let same_scoped = match (&self.source, &transport) {
            (
                state,
                OpeningTransport::PluginScoped {
                    playback: next_pb, ..
                },
            ) => state
                .scoped_playback()
                .is_some_and(|old_pb| Arc::ptr_eq(old_pb, next_pb)),
            _ => false,
        };
        let same_archive_staging = match (&self.source, &transport) {
            (
                state,
                OpeningTransport::ArchiveStaged {
                    staging: next_staging,
                    ..
                },
            ) => state
                .archive_staging()
                .is_some_and(|old| Arc::ptr_eq(old, next_staging)),
            _ => false,
        };
        if !same_scoped && !same_archive_staging {
            self.source.stop_active_transports();
        }

        self.reset_media_state(
            identity.photo.as_ref(),
            is_live,
            !is_live && self.on_eof.is_loop_file(),
        );
        self.eof_paused = false;
        self.source = MediaSourceState::Opening {
            entry_id,
            identity,
            transport,
            photo_restart_barrier: None,
            reattach_on_load: Vec::new(),
        };

        let mut ops = Vec::new();
        if unpause_after_eof {
            self.state.paused = false;
            ops.push(MpvOp::SetPropertyString {
                name: "pause".into(),
                value: "no".into(),
            });
        }
        ops
    }

    pub fn show_native_photo(&mut self, identity: MediaIdentity, size: (u32, u32)) {
        self.eof_paused = self.known_eof();
        self.reset_media_state(identity.photo.as_ref(), false, false);
        self.source = MediaSourceState::NativePhoto { identity };
        self.state.video_size = (size.0.into(), size.1.into());
    }

    pub(super) fn advance_audio_revision(&mut self) {
        self.state.paused_seek_target = None;
        self.state.audio_track_revision = self.state.audio_track_revision.wrapping_add(1);
    }

    pub(super) fn reset_audio_track(&mut self) {
        self.advance_audio_revision();
        self.state.audio.clear();
        self.state.audio_parameters = Default::default();
    }

    pub fn clear_chapters(&mut self) {
        // Refresh installs new vectors, so an idle player cannot reuse these buffers.
        self.native_chapter_slots = Vec::new();
        self.state.chapters = Arc::default();
        self.state.chapter_target = None;
        self.state.current_chapter = -1;
    }

    pub fn observe_native_chapter(&mut self, slot: i64) {
        let visible = if self.native_chapter_slots.is_empty() {
            slot.clamp(-1, self.state.chapters.len() as i64 - 1)
        } else {
            let count = self
                .native_chapter_slots
                .partition_point(|&s| s as i64 <= slot);
            count as i64 - 1
        };
        self.state
            .observe_transport(&super::SessionEvent::Chapter(visible));
        self.state.current_chapter = visible;
    }

    fn reset_media_state(&mut self, photo: Option<&Photo>, is_live: bool, loop_file: bool) {
        self.state.reset_transport();
        self.state.is_live = is_live;
        self.state.loop_file = loop_file;
        self.seekable = None;
        self.state.ab_start = None;
        self.state.ab_end = None;
        self.state.buffering = false;
        self.state.cache_end = None;
        self.state.photo_colour = photo.and_then(|p| p.colour).map(|c| c.display_name());
        self.state.photo_exif = photo.and_then(|p| p.exif.clone());
        self.state.aspect = AspectMode::Original;
        self.state.hflip = false;
        self.state.vflip = false;
        self.state.sub_delay = 0.;
        self.state.secondary_sub.clear();
        self.pending_external_subtitles.clear();
        self.state.current_sub_text = None;
        self.state.secondary_sub_text = None;
        self.reset_audio_track();
        self.state.audio_delay = 0.;
        self.state.ended = false;
        self.state.time_pos = 0.;
        self.state.duration = 0.;
        self.state.video_size = (0, 0);
        self.state.video_codec.clear();
        self.state.hwdec.clear();
        self.state.rotation = 0;
        self.state.tracks.clear();
        self.tracks_complete = false;
        self.extra_tracks.clear();
        self.clear_chapters();
        self.state.tags = Default::default();
    }

    /// Transitions the state machine to [`MediaSourceState::Idle`] on explicit stop or discard.
    pub fn transition_to_idle(&mut self, ended_now: bool) {
        self.eof_paused = ended_now || self.known_eof();
        self.source.stop_active_transports();
        self.source = MediaSourceState::Idle;
        self.reset_media_state(None, false, false);
    }

    fn capture_failed_recovery(&self, extra_rotate: u16) -> FailedRecovery {
        FailedRecovery {
            time_pos: self.state.time_pos,
            is_live: self.state.is_live,
            loop_file: self.state.loop_file,
            ab_start: self.state.ab_start,
            ab_end: self.state.ab_end,
            hflip: self.state.hflip,
            vflip: self.state.vflip,
            extra_rotate,
            aspect: self.state.aspect,
            sub_delay: self.state.sub_delay,
            audio_delay: self.state.audio_delay,
        }
    }

    /// Transitions `Opening` or `Loaded` into [`MediaSourceState::Failed`], preserving
    /// recoverable source descriptors and pre-failure playback parameters for retry or
    /// GPU-reset reload while cleanly resetting all live per-media state.
    pub fn transition_to_failed(&mut self, enhancements: FailedEnhancements, extra_rotate: u16) {
        let captured = self.capture_failed_recovery(extra_rotate);
        let next = match std::mem::take(&mut self.source) {
            MediaSourceState::Opening {
                identity,
                transport,
                ..
            } => match transport {
                OpeningTransport::Local => MediaSourceState::Failed {
                    identity,
                    transport: FailedTransport::Local,
                    enhancements,
                    recovery: captured,
                },
                OpeningTransport::ArchiveStaged { staging, .. } => {
                    staging.cleanup();
                    MediaSourceState::Failed {
                        identity,
                        transport: FailedTransport::ArchiveStaged,
                        enhancements,
                        recovery: captured,
                    }
                }
                OpeningTransport::DirectRemote {
                    relay, last_remote, ..
                } => {
                    relay.cancel();
                    MediaSourceState::Failed {
                        identity,
                        transport: FailedTransport::StoppedRemote { last_remote },
                        enhancements,
                        recovery: captured,
                    }
                }
                OpeningTransport::PluginScoped {
                    playback,
                    pending_chapters,
                    ..
                } => {
                    if playback.stream.is_cancelled() {
                        playback.stream.stop();
                        MediaSourceState::Idle
                    } else {
                        MediaSourceState::Failed {
                            identity,
                            transport: FailedTransport::PluginScoped { playback },
                            enhancements: FailedEnhancements {
                                timeline: enhancements.timeline.or(pending_chapters),
                                ..enhancements
                            },
                            recovery: captured,
                        }
                    }
                }
            },
            MediaSourceState::Loaded {
                identity,
                transport,
                ..
            } => match transport {
                LoadedTransport::Local => MediaSourceState::Failed {
                    identity,
                    transport: FailedTransport::Local,
                    enhancements,
                    recovery: captured,
                },
                LoadedTransport::ArchiveStaged { staging } => {
                    staging.cleanup();
                    MediaSourceState::Failed {
                        identity,
                        transport: FailedTransport::ArchiveStaged,
                        enhancements,
                        recovery: captured,
                    }
                }
                LoadedTransport::DirectRemote { relay, last_remote } => {
                    relay.cancel();
                    MediaSourceState::Failed {
                        identity,
                        transport: FailedTransport::StoppedRemote { last_remote },
                        enhancements,
                        recovery: captured,
                    }
                }
                LoadedTransport::PluginScoped { playback, .. } => {
                    if playback.stream.is_cancelled() {
                        playback.stream.stop();
                        MediaSourceState::Idle
                    } else {
                        MediaSourceState::Failed {
                            identity,
                            transport: FailedTransport::PluginScoped { playback },
                            enhancements,
                            recovery: captured,
                        }
                    }
                }
            },
            MediaSourceState::Failed {
                identity,
                transport,
                enhancements: prev_enhancements,
                recovery,
            } => MediaSourceState::Failed {
                identity,
                transport,
                enhancements: FailedEnhancements {
                    lut: enhancements.lut.or(prev_enhancements.lut),
                    tracks: if enhancements.tracks.is_empty() {
                        prev_enhancements.tracks
                    } else {
                        enhancements.tracks
                    },
                    timeline: enhancements.timeline.or(prev_enhancements.timeline),
                },
                recovery,
            },
            MediaSourceState::NativePhoto { identity } => {
                let transport = if identity.local_path.is_some() {
                    FailedTransport::Local
                } else {
                    FailedTransport::ArchiveStaged
                };
                MediaSourceState::Failed {
                    identity,
                    transport,
                    enhancements,
                    recovery: captured,
                }
            }
            MediaSourceState::Idle => MediaSourceState::Idle,
        };
        self.source = next;
        self.reset_media_state(None, false, false);
    }

    pub fn restore_failed_enhancements(&mut self, next: FailedEnhancements) {
        if let MediaSourceState::Failed { enhancements, .. } = &mut self.source {
            let preserved_timeline = enhancements.timeline.take();
            *enhancements = next;
            if enhancements.timeline.is_none() {
                enhancements.timeline = preserved_timeline;
            }
        }
    }

    /// Promotes [`MediaSourceState::Opening`] to [`MediaSourceState::Loaded`] and returns
    /// the attachment commands (`sub-add` / `audio-add`) and tracks to reattach.
    pub fn promote_opening_to_loaded(&mut self) -> (Vec<MpvOp>, Vec<Arc<dyn ExternalTrack>>) {
        let mut ops = vec![MpvOp::SyncVideoParams, MpvOp::QueryDurationIfMissing];
        let reattach;
        let mut installed_chapters = false;

        let prev = std::mem::take(&mut self.source);
        self.source = match prev {
            MediaSourceState::Opening {
                entry_id,
                identity,
                transport,
                reattach_on_load,
                ..
            } => {
                reattach = reattach_on_load;
                let loaded_transport = match transport {
                    OpeningTransport::Local => LoadedTransport::Local,
                    OpeningTransport::ArchiveStaged {
                        staging,
                        pending_subs,
                    } => {
                        for sub in pending_subs {
                            if let Some(sub_utf8) = sub.path.to_str() {
                                ops.push(MpvOp::cmd_async(&[
                                    "sub-add", sub_utf8, "auto", &sub.title,
                                ]));
                            }
                        }
                        LoadedTransport::ArchiveStaged { staging }
                    }
                    OpeningTransport::DirectRemote {
                        relay,
                        last_remote,
                        pending_subs,
                    } => {
                        for sub in pending_subs {
                            ops.push(MpvOp::cmd_async(&["sub-add", &sub, "auto"]));
                        }
                        LoadedTransport::DirectRemote { relay, last_remote }
                    }
                    OpeningTransport::PluginScoped {
                        playback,
                        pending_tracks,
                        pending_chapters,
                    } => {
                        let mut in_flight_adds = BTreeSet::new();
                        if !pending_tracks.is_empty() {
                            ops.push(MpvOp::RestoreAttachmentPolicy);
                            for track in pending_tracks {
                                let cmd = if track.audio { "audio-add" } else { "sub-add" };
                                let flags = if track.default { "select" } else { "auto" };
                                if let Ok(receipt) = self.receipts.next() {
                                    ops.push(MpvOp::cmd_reply(
                                        receipt,
                                        &[
                                            cmd,
                                            &track.url,
                                            flags,
                                            &track.label,
                                            track.lang.as_deref().unwrap_or(""),
                                        ],
                                    ));
                                    in_flight_adds.insert(receipt);
                                }
                            }
                        }
                        if let Some((owner, chapters)) = pending_chapters
                            && super::enhance::validate_plugin_chapters(&chapters).is_ok()
                        {
                            self.state.chapters = chapters;
                            self.state.update_timeline_chapter();
                            installed_chapters = true;
                            ops.push(MpvOp::InstallTimelineOwner(owner));
                        }
                        LoadedTransport::PluginScoped {
                            playback,
                            in_flight_adds,
                        }
                    }
                };
                MediaSourceState::Loaded {
                    entry_id,
                    identity,
                    transport: loaded_transport,
                    deferred_local_subs: Vec::new(),
                    dirty: DirtyFlags {
                        tracks: true,
                        chapters: !installed_chapters,
                        tags: true,
                    },
                }
            }
            other => {
                self.source = other;
                return (Vec::new(), Vec::new());
            }
        };
        ops.extend(self.reconcile_direct_remote_live());
        ops.push(MpvOp::LogLoaded);
        (ops, reattach)
    }
}

#[cfg(test)]
mod tests;
