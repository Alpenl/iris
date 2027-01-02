//! The worker owns the still decoder or libmpv renderer. The desktop exchanges
//! small commands and the latest image, never decoder handles or a frame queue.
#![forbid(unsafe_code)]

use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};
pub use iris_core::Receipt;
use iris_core::{AudioLevels, Command, LoadId, State};
pub use iris_mpv::{LiveStream, LiveWriter, Push};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread::JoinHandle,
};

mod follower;
mod geometry;
mod landmarks;
mod local;
mod preview;
mod renderer;
#[cfg(test)]
mod timeline;
mod track;
mod worker;

pub use follower::{FOLLOWER_PREROLL, FollowerFrames};
pub use geometry::VideoLayout;
pub use iris_core::VideoAspect;
pub use landmarks::TimelineInfo;
pub use preview::{SoftwareProbe, SoftwareResume, Thumbnail, drain_previews, poster, resume_frame};
pub use track::TrackName;
pub use worker::color::SourceColor;
pub use worker::still::{EmbeddedSensor, RawFormat, thumbnail};
pub use worker::subtitles::style::{
    DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUBTITLE_BG_OPACITY, DEFAULT_SUBTITLE_BORDER_SIZE,
    DEFAULT_SUBTITLE_SHADOW_OFFSET, MAX_SECONDARY_SUB_POS, MAX_SUBTITLE_BORDER_SIZE,
    MAX_SUBTITLE_FONT_CHARS, MAX_SUBTITLE_SHADOW_OFFSET, SubtitleAssOverride, SubtitleLang,
    SubtitleStyle, SubtitleStyleError, secondary_sub_pos_value, subtitle_back_color_hex,
    validate_subtitle_font,
};
pub use worker::subtitles::{MAX_SUBTITLE_BYTES, SubtitleSnapshot, SubtitleTrack};

#[cfg(target_os = "macos")]
pub use iris_mpv::render::SurfaceFrame;

#[derive(Debug, Clone, Copy)]
pub enum VideoOutput {
    Software,
    #[cfg(target_os = "macos")]
    PreferSurface,
}

/// A preference cannot select an output by itself. A manual choice must
/// resolve against this new client's current menu before the first sample.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioRoute {
    pub device: Option<[u8; 32]>,
    pub policy: iris_core::audio_output::OutputPolicy,
}

impl AudioRoute {
    /// A system default can point to a different physical receiver at any
    /// time. Its bitstream opt-in belongs only to the current playback.
    pub fn for_next_load(mut self) -> Self {
        if self.device.is_none() {
            self.policy.passthrough = iris_core::audio_output::Passthrough::Off;
        }
        self
    }
}

#[derive(Default)]
pub enum PlaybackInput {
    #[default]
    File,
    /// A local master with normal playback and per-picture synchronization timing.
    SyncMaster,
    /// A local video decoded ahead for FollowerFrames. Audio belongs to the master.
    SilentFollower,
    /// A private, extensionless stage. Reject non-images without libmpv.
    Photo,
    Split(PathBuf),
    Live(LiveStream),
}

pub struct PlaybackOptions {
    pub input: PlaybackInput,
    pub video: VideoOutput,
    pub audio: AudioRoute,
}

impl PlaybackOptions {
    pub fn new(video: VideoOutput) -> Self {
        Self {
            video,
            audio: Default::default(),
            input: Default::default(),
        }
    }
}

#[derive(Debug)]
pub enum Frame {
    /// Packed BGRA for GPUI's single-frame image upload.
    Bgra {
        width: u32,
        height: u32,
        bgra: Vec<u8>,
    },
    #[cfg(target_os = "macos")]
    Surface(SurfaceFrame),
}

/// Real media-backend counters observed directly from libmpv properties.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlaybackStats {
    pub vo_dropped_frames: Option<u64>,
    pub decoder_dropped_frames: Option<u64>,
    pub audio_active: bool,
    /// Last decoder A/V clock difference, in ms. Unknown while initializing.
    pub av_sync_ms: Option<i32>,
}

#[derive(Debug)]
pub struct Update {
    pub id: LoadId,
    pub state: State,
    /// Stamp from the file handle that supplied a decoded, oriented still.
    /// Does not grant access to a pathname or any other load.
    pub still_revision: Option<iris_base::fs_util::FileStamp>,
    /// Verified container and oriented sensor dimensions for an embedded JPEG.
    pub embedded_sensor: Option<EmbeddedSensor>,
    /// Oriented size of a still whose frame was sampled down to be shown.
    pub full_size: Option<(u32, u32)>,
    /// Latest snapshot for this load. Never merged across clocks or loads.
    pub timeline: Option<Arc<TimelineInfo>>,
    /// Observed decoder input for the current track, independent of frame coalescing.
    pub source_color: Option<Arc<SourceColor>>,
    pub output: iris_core::audio_output::OutputSnapshot,
    /// The file's own names, in the order of `State::audio`.
    pub audio_names: Arc<[TrackName]>,
    pub subtitles: SubtitleSnapshot,
    /// Real playback counters observed from the active media backend.
    pub stats: PlaybackStats,
    pub frame: Option<Frame>,
    /// Media position of this picture. Explicit sync inputs use the render
    /// deadline during playback. Other images carry the observed position.
    /// State-only updates cannot retime an image already in the slot.
    pub frame_position: Option<std::time::Duration>,
    // Only an explicit follower retains pictures displaced before take().
    earlier: std::collections::VecDeque<(std::time::Duration, Frame)>,
    /// Geometry belongs to this frame. Stills and cover art have none.
    pub video: Option<VideoLayout>,
    /// Completion order is independent of the coalesced frame and clock.
    pub receipts: Vec<Receipt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Open,
    ImageLimit,
    ImageProfile,
    ImageUnsupported,
    Decoder,
    Audio,
    Render,
    Surface,
    Busy,
    Closed,
    Worker,
}

type Delivery = Result<Update, Error>;

const COMMAND_LIMIT: usize = 8;

struct Shared {
    // Reserve a return slot before accepting a command. This bounds the
    // channel, deferred work and all unconsumed receipts together.
    outstanding: AtomicUsize,
    output: VideoOutput,
    audio: AudioRoute,
    input: PlaybackInput,
    resume: Option<SoftwareResume>,
    subtitle_input: worker::subtitles::SubtitleInput,
    latest: Mutex<Option<Delivery>>,
    stop: CancelToken,
    visible: AtomicBool,
    /// Percent of the picture height below embedded captions.
    caption_lift: AtomicU32,
    secondary_sub_pos: AtomicU32,
    subtitle_style: Mutex<SubtitleStyle>,
    subtitle_style_version: AtomicU64,
    preview_source: std::sync::OnceLock<preview::Grant>,
    timed_video: AtomicBool,
}

impl Shared {
    fn new(output: VideoOutput) -> Self {
        Self {
            output,
            audio: Default::default(),
            input: Default::default(),
            resume: None,
            subtitle_input: Default::default(),
            outstanding: AtomicUsize::new(0),
            latest: Mutex::new(None),
            stop: CancelToken::new(),
            visible: AtomicBool::new(true),
            caption_lift: AtomicU32::new(0),
            secondary_sub_pos: AtomicU32::new(u32::MAX),
            subtitle_style: Mutex::new(SubtitleStyle::default()),
            subtitle_style_version: AtomicU64::new(0),
            preview_source: Default::default(),
            timed_video: AtomicBool::new(false),
        }
    }

    fn submit(&self, sender: &SyncSender<Command>, command: Command) -> Result<(), Error> {
        if self.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        self.outstanding
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < COMMAND_LIMIT).then_some(count + 1)
            })
            .map_err(|_| Error::Busy)?;
        sender.try_send(command).map_err(|error| {
            self.outstanding.fetch_sub(1, Ordering::Relaxed);
            match error {
                TrySendError::Full(_) => Error::Busy,
                TrySendError::Disconnected(_) => Error::Closed,
            }
        })
    }

    fn take(&self) -> Option<Delivery> {
        let delivery = self.latest.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(Ok(update)) = &delivery {
            let count = update.receipts.len();
            let outstanding = self.outstanding.fetch_sub(count, Ordering::Relaxed);
            debug_assert!(outstanding >= count);
        }
        delivery
    }

    fn publish(&self, mut delivery: Delivery) {
        self.timed_video.store(
            delivery
                .as_ref()
                .is_ok_and(|update| update.state.can_step_frames),
            Ordering::Release,
        );
        let mut slot = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        // A clock tick may supersede state but must never erase an undrawn
        // image. Release the displaced buffer outside the critical section.
        if let (Ok(latest), Some(Ok(previous))) = (&mut delivery, slot.as_mut()) {
            if matches!(self.input, PlaybackInput::SilentFollower) && previous.id == latest.id {
                latest.retain_follower_frames(previous);
            }
            if latest.frame.is_none() {
                latest.frame = previous.frame.take();
                latest.frame_position = previous.frame_position;
                latest.video = previous.video;
                latest.still_revision = previous
                    .still_revision
                    .filter(|_| previous.id == latest.id && latest.state.still_image);
            }
            if !previous.receipts.is_empty() {
                previous.receipts.append(&mut latest.receipts);
                latest.receipts = std::mem::take(&mut previous.receipts);
            }
            debug_assert!(latest.receipts.len() <= COMMAND_LIMIT);
        }
        // A terminal error explicitly revokes this load and all its commands.
        // The application drops pending intents together in Player::failed.
        let old = slot.replace(delivery);
        drop(slot);
        drop(old);
    }
}

pub struct Playback {
    id: LoadId,
    shared: Arc<Shared>,
    commands: SyncSender<Command>,
    thread: Option<JoinHandle<()>>,
    preview_worker: Option<JoinHandle<()>>,
}

impl Playback {
    /// The notifier runs on the worker, outside all locks. It must only post
    /// a coalescible signal, and never block or call UI code.
    pub fn start(
        id: LoadId,
        path: PathBuf,
        volume: u8,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, Error> {
        Self::start_with_output(
            id,
            path,
            volume.into(),
            PlaybackOptions::new(VideoOutput::Software),
            notify,
        )
    }

    /// As with `start`, notifications may only post a wakeup. Native presentation
    /// is optional. A client selecting it must also accept software frames.
    pub fn start_with_output(
        id: LoadId,
        path: PathBuf,
        levels: AudioLevels,
        options: PlaybackOptions,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, Error> {
        Self::start_inner::<false>(id, path, levels, options, None, notify)
    }

    /// Exercise real demux, decoding and time on builders without a device.
    /// This constructor is never selected automatically on output failure.
    #[cfg(feature = "test-audio-clock")]
    pub fn start_with_test_clock(
        id: LoadId,
        path: PathBuf,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, Error> {
        Self::start_inner::<true>(
            id,
            path,
            0.into(),
            PlaybackOptions::new(VideoOutput::Software),
            None,
            notify,
        )
    }

    fn start_inner<const TIMED_NULL: bool>(
        id: LoadId,
        path: PathBuf,
        levels: AudioLevels,
        options: PlaybackOptions,
        resume: Option<SoftwareResume>,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, Error> {
        if !path.is_absolute() || path.to_str().is_none() {
            return Err(Error::Open);
        }
        if let PlaybackInput::Split(audio) = &options.input
            && (!audio.is_absolute() || audio.to_str().is_none() || audio == &path)
        {
            return Err(Error::Open);
        }
        // The follower retains decoded frames across ticks. A native lease
        // would exhaust the renderer's small pool during pre-roll.
        let output = if matches!(options.input, PlaybackInput::SilentFollower) {
            VideoOutput::Software
        } else {
            options.video
        };
        let shared = Arc::new(Shared {
            resume,
            audio: options.audio,
            input: options.input,
            ..Shared::new(output)
        });
        let inner = Arc::clone(&shared);
        let (commands, incoming) = sync_channel(COMMAND_LIMIT);
        let thread = spawn_thread(ThreadRole::MpvEventPump, move || {
            let result =
                worker::run::<TIMED_NULL>(id, &path, levels.bounded(), &inner, incoming, &notify);
            if let Err(failure) = result
                && !inner.stop.is_cancelled()
            {
                inner.publish(Err(failure));
                notify();
            }
        })
        .map_err(|_| Error::Worker)?;
        Ok(Self {
            id,
            shared,
            commands,
            thread: Some(thread),
            preview_worker: None,
        })
    }

    pub fn id(&self) -> LoadId {
        self.id
    }

    pub fn take(&self) -> Option<Delivery> {
        self.shared.take()
    }

    pub fn send(&self, command: Command) -> Result<(), Error> {
        if command.id() != self.id {
            return Err(Error::Closed);
        }
        self.shared.submit(&self.commands, command)?;
        self.wake();
        Ok(())
    }

    pub fn set_visible(&self, visible: bool) {
        if self.shared.visible.swap(visible, Ordering::Relaxed) != visible {
            self.wake();
        }
    }

    /// Embedded captions are part of the picture. Raise them, in percent of
    /// its height, while something covers its lower edge.
    pub fn lift_captions(&self, percent: u32) {
        let percent = percent.min(100);
        if self.shared.caption_lift.swap(percent, Ordering::Relaxed) != percent {
            self.wake();
        }
    }

    /// Sets mpv `secondary-sub-pos` (`0..=150%`, clamped via [`secondary_sub_pos_value`]).
    pub fn set_secondary_sub_pos(&self, pos: u16) {
        let clamped = u32::from(pos.min(MAX_SECONDARY_SUB_POS));
        if self
            .shared
            .secondary_sub_pos
            .swap(clamped, Ordering::Relaxed)
            != clamped
        {
            self.wake();
        }
    }

    /// Applies validated subtitle language and styling preferences via libmpv
    /// property APIs (never command string concatenation).
    pub fn set_subtitle_style(&self, style: SubtitleStyle) -> Result<(), SubtitleStyleError> {
        let clean = style.validate()?;
        let changed = {
            let mut slot = self
                .shared
                .subtitle_style
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *slot == clean {
                false
            } else {
                *slot = clean;
                true
            }
        };
        if changed {
            self.shared
                .subtitle_style_version
                .fetch_add(1, Ordering::Release);
            self.wake();
        }
        Ok(())
    }

    fn wake(&self) {
        if let Some(worker) = self.thread.as_ref() {
            worker.thread().unpark();
        }
    }

    pub fn cancel(&self) {
        if let PlaybackInput::Live(stream) = &self.shared.input {
            stream.cancel();
        }
        self.shared.stop.cancel();
        self.wake();
    }

    /// Called off the UI thread after the session has been invalidated.
    pub fn shutdown(mut self) -> Result<(), Error> {
        self.join()
    }

    fn join(&mut self) -> Result<(), Error> {
        self.cancel();
        let mut result = Ok(());
        for worker in [self.thread.take(), self.preview_worker.take()]
            .into_iter()
            .flatten()
        {
            if worker.join().is_err() {
                result = Err(Error::Worker);
            }
        }
        result
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

#[cfg(test)]
impl Update {
    pub(crate) fn empty(id: LoadId) -> Self {
        Self {
            id,
            state: State::default(),
            still_revision: None,
            embedded_sensor: None,
            full_size: None,
            timeline: None,
            source_color: None,
            output: Default::default(),
            audio_names: Default::default(),
            subtitles: Default::default(),
            stats: PlaybackStats::default(),
            frame: None,
            frame_position: None,
            earlier: Default::default(),
            video: None,
            receipts: Vec::new(),
        }
    }
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    use iris_core::{Action, Session};

    fn commands() -> (Session, LoadId) {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        assert!(session.observe(id, State::default()));
        (session, id)
    }

    #[test]
    fn merging_frames_keeps_all_completions_and_reserves_their_slots_until_taken() {
        let (session, id) = commands();
        let shared = Shared::new(VideoOutput::Software);
        let (sender, receiver) = sync_channel(1);
        let publish = |receipts| {
            shared.publish(Ok(Update {
                receipts,
                ..Update::empty(id)
            }))
        };
        let mut expected = Vec::new();
        for index in 0..COMMAND_LIMIT {
            let action = match index {
                0 => Action::Volume(90),
                1 => Action::SpeedPercent(150),
                _ => Action::Mute(true),
            };
            let command = session.command(action).unwrap();
            shared.submit(&sender, command).unwrap();
            assert_eq!(receiver.try_recv().unwrap(), command);
            let receipt = if index < 2 || index.is_multiple_of(2) {
                Receipt::Rejected(command)
            } else {
                Receipt::Applied(command)
            };
            expected.push(receipt);
            publish(vec![receipt]);
            publish(Vec::new());
        }
        let next = session.command(Action::Toggle).unwrap();
        assert_eq!(shared.submit(&sender, next), Err(Error::Busy));
        let update = shared.take().unwrap().unwrap();
        assert_eq!(update.receipts, expected);
        assert!(shared.take().is_none());
        assert_eq!(shared.submit(&sender, next), Ok(()));
    }

    #[test]
    fn rejected_sends_release_their_slots_and_cancellation_needs_no_consumer() {
        let (session, _) = commands();
        let shared = Shared::new(VideoOutput::Software);
        let (sender, receiver) = sync_channel(1);
        let command = || session.command(Action::Toggle).unwrap();
        shared.submit(&sender, command()).unwrap();
        for _ in 0..COMMAND_LIMIT {
            assert_eq!(shared.submit(&sender, command()), Err(Error::Busy));
        }
        receiver.try_recv().unwrap();
        drop(receiver);
        assert_eq!(shared.submit(&sender, command()), Err(Error::Closed));
        assert_eq!(shared.outstanding.load(Ordering::Relaxed), 1);

        let (sender, _receiver) = sync_channel(COMMAND_LIMIT);
        for _ in 1..COMMAND_LIMIT {
            shared.submit(&sender, command()).unwrap();
        }
        assert_eq!(shared.submit(&sender, command()), Err(Error::Busy));
        shared.stop.cancel();
        assert_eq!(shared.submit(&sender, command()), Err(Error::Closed));
    }
}
