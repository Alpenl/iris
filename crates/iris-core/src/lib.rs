//! Playback rules. No engine, window, filesystem or persistence handles.
#![forbid(unsafe_code)]

pub mod annotations;
mod audio;
pub mod audio_output;
pub mod history;
pub mod library;
pub mod locale;
mod navigation;
pub mod playlist;
mod profile;
pub mod resource;
mod time_parse;
pub use profile::ProfileMode;

pub use audio::{AudioLevels, AudioTrack, MAX_AUDIO_DELAY_MS};
pub use navigation::{AbLoop, Chapter};

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

fn next_seq(sequence: &AtomicU64) -> Option<u64> {
    sequence
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .ok()
}

/// Process-local identity. Two windows opening the same file must never accept
/// one another's frames, even if both are on their first request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadId(u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Empty,
    Opening,
    Playing,
    Paused,
    Ended,
    Failed,
    Closed,
}

/// Only the media clock can confirm progress, pause and end-of-file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    /// The picture viewer owns presentation, including animated pictures.
    pub still_image: bool,
    /// A multi-frame picture with its own clock, independent of video EOF.
    pub animated_image: bool,
    /// The current picture is retained after a frame failed to decode.
    pub animation_failed: bool,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub paused: bool,
    pub ended: bool,
    pub volume: u8,
    pub muted: bool,
    pub volume_boost: bool,
    pub audio_delay_ms: i16,
    pub audio: Option<AudioTrack>,
    /// Only the menu identity crosses the copyable clock state.
    pub output_menu: Option<audio_output::OutputMenu>,
    pub chapter: Option<Chapter>,
    pub ab_loop: AbLoop,
    pub speed_percent: u16,
    pub pitch_correction: bool,
    /// Decoder policy read from the current video. None means unavailable.
    pub hwdec: Option<Hwdec>,
    /// Actual decoder, independent of the policy. Auto may use software.
    pub hwdec_active: Option<bool>,
    /// Confirmed filter policy, not a claim about a particular frame.
    pub deinterlace: Option<DeinterlaceMode>,
    /// Confirmed controls on the actual renderer and current video track.
    pub video_adjustments: Option<VideoAdjustments>,
    /// A timed video frame has been decoded in this load.
    pub can_step_frames: bool,
}

impl State {
    pub fn can_toggle_animation(&self) -> bool {
        self.still_image && self.animated_image && !self.animation_failed && !self.ended
    }

    fn normalize_picture(&mut self) {
        if !self.still_image {
            self.animated_image = false;
            self.animation_failed = false;
            return;
        }
        self.can_step_frames = false;
        self.video_adjustments = None;
        self.duration = None;
        self.position = Duration::ZERO;
        self.ended = false;
        if self.animation_failed {
            self.animated_image = false;
        }
        if !self.animated_image {
            self.paused = true;
        }
    }

    /// A confirmed end fills the seek bar even if the last PTS falls short
    /// of the declared duration. Relative seeks always use `position`.
    pub fn timeline_position(&self) -> Duration {
        if self.ended {
            self.duration.unwrap_or(self.position)
        } else {
            self.position
        }
    }

    /// Parse against the observed clock at submission, never a speculative seek.
    pub fn jump(&self, input: &str) -> Option<Action> {
        let total = self.duration?;
        let position = time_parse::parse_jump_timestamp(
            input,
            self.position.as_secs_f64(),
            total.as_secs_f64(),
        )?;
        Duration::try_from_secs_f64(position)
            .ok()
            .map(|t| Action::Seek(t.min(total)))
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            still_image: false,
            animated_image: false,
            animation_failed: false,
            position: Duration::ZERO,
            duration: None,
            paused: false,
            ended: false,
            volume: 100,
            muted: false,
            volume_boost: false,
            audio_delay_ms: 0,
            audio: None,
            output_menu: None,
            chapter: None,
            ab_loop: AbLoop::Off,
            speed_percent: 100,
            pitch_correction: true,
            hwdec: None,
            hwdec_active: None,
            deinterlace: None,
            video_adjustments: None,
            can_step_frames: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hwdec {
    AutoSafe,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeinterlaceMode {
    Auto,
    Yes,
    No,
}

/// Relative to the renderer defaults. Zero is neutral for all four controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoAdjustments {
    pub revision: u64,
    pub brightness: i8,
    pub contrast: i8,
    pub saturation: i8,
    pub gamma: i8,
}

impl VideoAdjustments {
    pub fn permits(self, target: Self) -> bool {
        self.revision != 0
            && self.revision == target.revision
            && self != target
            && [
                target.brightness,
                target.contrast,
                target.saturation,
                target.gamma,
            ]
            .into_iter()
            .all(|value| (-100..=100).contains(&value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoAction {
    ZoomIn,
    ZoomOut,
    RotateClockwise,
    RotateCounterclockwise,
    FlipHorizontal,
    FlipVertical,
    CycleAspect,
    Aspect(VideoAspect),
}

impl VideoAction {
    /// Quarter-turn rotations and axis flips supported directly on still pixels.
    pub const fn applies_to_still(self) -> bool {
        matches!(
            self,
            Self::RotateClockwise
                | Self::RotateCounterclockwise
                | Self::FlipHorizontal
                | Self::FlipVertical
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoAspect {
    #[default]
    Original,
    Ratio16x9,
    Ratio4x3,
    Ratio21x9,
    FillCrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleSlot {
    Primary,
    Secondary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleAction {
    Attach(SubtitleSlot),
    Select(SubtitleSlot, Option<u32>),
    Remove(u32),
    Swap,
    DelayByMs(i32),
    ResetDelay,
    /// A subtitle track inside the file. Replaces the primary external one.
    Embedded {
        id: Option<u32>,
        revision: u64,
    },
    /// Resolve the adjacent line when the preceding motion has settled.
    SeekLine {
        revision: u64,
        forward: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    Replay,
    Seek(Duration),
    /// Signed seconds. Resolve relative to the backend's latest media clock.
    SeekBy(i32),
    FrameForward,
    FrameBack,
    Volume(u8),
    Mute(bool),
    VolumeBoost(bool),
    AudioDelayMs(i16),
    AudioOutput(audio_output::OutputRequest),
    AudioEffects {
        device: audio_output::DeviceChoice,
        effects: audio_output::AudioEffects,
    },
    Subtitle(SubtitleAction),
    SelectAudio(AudioTrack),
    CycleAudio,
    PrevChapter,
    NextChapter,
    CycleAbLoop,
    ClearAbLoop,
    SpeedPercent(u16),
    PitchCorrection(bool),
    Hwdec(Hwdec),
    Deinterlace(DeinterlaceMode),
    VideoAdjust(VideoAdjustments),
    Video(VideoAction),
}

/// Constructed only for the current live session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    id: LoadId,
    // A repeated value in one load is still a distinct user request.
    sequence: u64,
    action: Action,
}

impl Command {
    pub fn id(self) -> LoadId {
        self.id
    }

    pub fn action(self) -> Action {
        self.action
    }
}

/// Acknowledgements identify the submitted request, never a media clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receipt {
    Applied(Command),
    Rejected(Command),
}

impl Receipt {
    pub fn command(self) -> Command {
        match self {
            Self::Applied(command) | Self::Rejected(command) => command,
        }
    }
}

#[derive(Default)]
pub struct Session {
    active: Option<LoadId>,
    phase: Phase,
    state: State,
}

impl Session {
    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn begin(&mut self) -> Option<LoadId> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(1);
        if self.phase == Phase::Closed {
            return None;
        }
        let id = LoadId(next_seq(&SEQUENCE)?);
        self.active = Some(id);
        self.state = State {
            volume: self.state.volume,
            muted: self.state.muted,
            volume_boost: self.state.volume_boost,
            ..State::default()
        };
        self.phase = Phase::Opening;
        Some(id)
    }

    pub fn is_current(&self, id: LoadId) -> bool {
        self.active == Some(id)
    }

    pub fn observe(&mut self, id: LoadId, mut state: State) -> bool {
        if !self.is_current(id) {
            return false;
        }
        state.normalize_picture();
        state.duration = state.duration.filter(|d| !d.is_zero());
        state.chapter = state
            .chapter
            .filter(|c| c.count > 0 && c.ordinal <= c.count);
        state.volume = state.volume.min(state.volume_limit());
        state.audio_delay_ms = state
            .audio_delay_ms
            .clamp(-MAX_AUDIO_DELAY_MS, MAX_AUDIO_DELAY_MS);
        if let Some(length) = state.duration {
            state.position = state.position.min(length);
        }
        self.phase = match (state.ended, state.paused) {
            (true, _) => Phase::Ended,
            (_, true) => Phase::Paused,
            _ => Phase::Playing,
        };
        self.state = state;
        true
    }

    pub fn command(&self, action: Action) -> Option<Command> {
        let id = self.active?;
        let s = &self.state;
        if self.phase == Phase::Opening
            || (s.still_image
                && !matches!(action, Action::Video(v) if v.applies_to_still())
                && !(s.can_toggle_animation() && action == Action::Toggle))
        {
            return None;
        }
        let live_video = s.can_step_frames && !s.ended;
        let action = match action {
            Action::Toggle if s.ended => Action::Replay,
            Action::Seek(pos) => Action::Seek(pos.min(s.duration?)),
            Action::Subtitle(SubtitleAction::SeekLine { .. }) if s.duration.is_none() => {
                return None;
            }
            Action::SeekBy(0) => return None,
            Action::SeekBy(secs) => {
                // Keep the delta relative until execution.
                let len = s.duration?;
                if Duration::from_secs(u64::from(secs.unsigned_abs())) >= len {
                    Action::Seek(if secs < 0 { Duration::ZERO } else { len })
                } else {
                    Action::SeekBy(secs)
                }
            }
            Action::FrameForward
            | Action::Hwdec(_)
            | Action::Deinterlace(_)
            | Action::VideoAdjust(_)
                if !live_video =>
            {
                return None;
            }
            Action::FrameBack if !s.can_step_frames => return None,
            Action::Hwdec(_) if s.hwdec.is_none() => return None,
            Action::Deinterlace(_) if s.deinterlace.is_none() => return None,
            Action::VideoAdjust(t) if !s.video_adjustments?.permits(t) => return None,
            Action::Volume(v) => Action::Volume(v.min(s.volume_limit())),
            Action::AudioDelayMs(ms) => {
                Action::AudioDelayMs(ms.clamp(-MAX_AUDIO_DELAY_MS, MAX_AUDIO_DELAY_MS))
            }
            Action::AudioOutput(r) if !s.output_menu?.contains(r.device) => return None,
            Action::AudioEffects { device, .. } if !s.output_menu?.contains(device) => return None,
            Action::SelectAudio(c) if !s.audio?.includes(c) => return None,
            Action::CycleAudio if s.audio.is_none_or(|t| t.count < 2) => return None,
            Action::PrevChapter if s.chapter.is_none() => return None,
            Action::NextChapter if s.chapter.is_none_or(|c| c.ordinal >= c.count) => return None,
            Action::CycleAbLoop
                if s.duration.is_none() || (!s.can_step_frames && s.audio.is_none()) =>
            {
                return None;
            }
            Action::ClearAbLoop if s.duration.is_none() && s.ab_loop == AbLoop::Off => return None,
            Action::SpeedPercent(p) => Action::SpeedPercent(p.clamp(25, 400)),
            other => other,
        };
        static NEXT_COMMAND: AtomicU64 = AtomicU64::new(1);
        Some(Command {
            id,
            sequence: next_seq(&NEXT_COMMAND)?,
            action,
        })
    }

    pub fn fail(&mut self, id: LoadId) -> bool {
        self.is_current(id) && {
            (self.active, self.phase) = (None, Phase::Failed);
            true
        }
    }

    pub fn close(&mut self) -> bool {
        self.active = None;
        std::mem::replace(&mut self.phase, Phase::Closed) != Phase::Closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_adjustments_need_the_live_renderer_track_and_bounded_values() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let initial = VideoAdjustments {
            revision: 7,
            ..VideoAdjustments::default()
        };
        let valid = VideoAdjustments {
            gamma: 100,
            brightness: -100,
            ..initial
        };
        let state = State {
            can_step_frames: true,
            video_adjustments: Some(initial),
            ..State::default()
        };
        let mut s_no_step = state;
        s_no_step.can_step_frames = false;
        let mut s_ended = state;
        s_ended.ended = true;
        let mut s_still = state;
        s_still.still_image = true;
        let mut s_no_adj = state;
        s_no_adj.video_adjustments = None;
        for invalid in [s_no_step, s_ended, s_still, s_no_adj] {
            assert!(session.observe(id, invalid));
            assert!(session.command(Action::VideoAdjust(valid)).is_none());
        }
        assert!(session.observe(id, state));
        for (rev, c, s) in [(7, 0, 0), (8, 0, 0), (7, 101, 0), (7, 0, -101)] {
            let mut adj = if (rev, c, s) == (7, 0, 0) {
                initial
            } else {
                valid
            };
            adj.revision = rev;
            if c != 0 {
                adj.contrast = c;
            }
            if s != 0 {
                adj.saturation = s;
            }
            assert!(session.command(Action::VideoAdjust(adj)).is_none());
        }
        assert!(session.command(Action::VideoAdjust(valid)).is_some());
        assert_eq!(session.state(), state);
        let next = session.begin().unwrap();
        assert!(session.observe(next, State::default()));
        assert!(session.command(Action::VideoAdjust(valid)).is_none());
    }

    #[test]
    fn decoder_choices_belong_only_to_a_live_observed_video() {
        let mut player = Session::default();
        let id = player.begin().unwrap();
        let hardware = Action::Hwdec(Hwdec::AutoSafe);
        let fields = Action::Deinterlace(DeinterlaceMode::Yes);
        let video = State {
            can_step_frames: true,
            paused: true,
            hwdec: Some(Hwdec::Off),
            hwdec_active: Some(false),
            deinterlace: Some(DeinterlaceMode::No),
            ..State::default()
        };
        let mut s_no_step = video;
        s_no_step.can_step_frames = false;
        let mut s_still = video;
        s_still.still_image = true;
        let mut s_ended = video;
        s_ended.ended = true;
        let mut s_no_dec = video;
        s_no_dec.hwdec = None;
        s_no_dec.deinterlace = None;
        for state in [s_no_step, s_still, s_ended, s_no_dec] {
            assert!(player.observe(id, state));
            assert!(player.command(hardware).is_none());
            assert!(player.command(fields).is_none());
        }
        assert!(player.observe(id, video));
        assert_eq!(player.command(hardware).unwrap().id(), id);
        assert_eq!(player.command(fields).unwrap().action(), fields);
        assert_eq!(player.state(), video);
        let fresh = player.begin().unwrap();
        assert!(!player.observe(id, video));
        assert!(player.observe(fresh, State::default()));
        assert_eq!(player.state().hwdec_active, None);
        assert!(player.command(hardware).is_none());
    }

    #[test]
    fn output_choice_requires_the_observed_menu_even_for_automatic_selection() {
        use audio_output::{
            DeviceChoice, OutputDevice, OutputRequest, OutputSnapshot, OutputStatus,
        };
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let auto = DeviceChoice {
            revision: 1,
            index: 0,
        };
        let action = |device| {
            Action::AudioOutput(OutputRequest {
                device,
                policy: Default::default(),
            })
        };
        let mut snapshot = OutputSnapshot {
            devices: vec![OutputDevice {
                fingerprint: None,
                choice: auto,
                label: String::new(),
            }]
            .into(),
            ..OutputSnapshot::default()
        };
        let state = |snapshot: &OutputSnapshot| State {
            output_menu: snapshot.menu(),
            ..State::default()
        };
        assert!(session.observe(id, state(&snapshot)));
        assert!(session.command(action(auto)).is_none());
        snapshot.status = OutputStatus::Reselect;
        assert!(session.observe(id, state(&snapshot)));
        assert_eq!(session.command(action(auto)).unwrap().id(), id);
        for stale in [
            DeviceChoice {
                revision: 2,
                ..auto
            },
            DeviceChoice { index: 1, ..auto },
        ] {
            assert!(session.command(action(stale)).is_none());
        }
        snapshot.status = OutputStatus::Restoring;
        assert!(session.observe(id, state(&snapshot)));
        assert!(session.command(action(auto)).is_none());
        let next = session.begin().unwrap();
        assert!(session.observe(next, State::default()));
        assert!(session.command(action(auto)).is_none());
    }

    #[test]
    fn only_an_active_picture_clock_accepts_toggle_and_never_drives_video_eof() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let image = State {
            still_image: true,
            animated_image: true,
            duration: Some(Duration::from_secs(2)),
            ended: true,
            can_step_frames: true,
            ..State::default()
        };
        assert!(session.observe(id, image));
        assert_eq!(session.phase(), Phase::Playing);
        assert_eq!(session.state().duration, None);
        assert!(!session.state().can_step_frames);
        assert_eq!(
            session.command(Action::Toggle).unwrap().action(),
            Action::Toggle
        );
        for action in [
            Action::FrameForward,
            Action::Replay,
            Action::Volume(20),
            Action::SeekBy(1),
        ] {
            assert!(session.command(action).is_none());
        }
        assert!(session.observe(
            id,
            State {
                paused: true,
                ..image
            }
        ));
        assert_eq!(session.phase(), Phase::Paused);
        assert!(session.command(Action::Toggle).is_some());
        assert!(session.observe(
            id,
            State {
                animation_failed: true,
                ..image
            }
        ));
        assert_eq!(session.phase(), Phase::Paused);
        assert!(session.command(Action::Toggle).is_none());
        assert!(!session.state().animated_image);
        let next = session.begin().unwrap();
        assert!(!session.observe(id, image));
        assert!(session.observe(
            next,
            State {
                still_image: false,
                ..image
            }
        ));
        assert!(!session.state().animated_image);
        assert!(!session.state().animation_failed);
    }

    #[test]
    fn stills_never_accept_transport_and_a_fresh_video_recovers_it() {
        let mut session = Session::default();
        let image = session.begin().unwrap();
        assert!(session.observe(
            image,
            State {
                still_image: true,
                paused: true,
                ..State::default()
            }
        ));
        for action in [
            Action::Toggle,
            Action::Replay,
            Action::Volume(5),
            Action::SpeedPercent(125),
            Action::Video(VideoAction::ZoomIn),
            Action::Video(VideoAction::ZoomOut),
            Action::Video(VideoAction::CycleAspect),
            Action::Video(VideoAction::Aspect(VideoAspect::Ratio16x9)),
        ] {
            assert!(session.command(action).is_none());
        }
        for action in [
            VideoAction::RotateClockwise,
            VideoAction::RotateCounterclockwise,
            VideoAction::FlipHorizontal,
            VideoAction::FlipVertical,
        ] {
            assert_eq!(
                session.command(Action::Video(action)).unwrap().action(),
                Action::Video(action)
            );
        }
        let video = session.begin().unwrap();
        assert!(!session.state().still_image);
        assert!(!session.observe(
            image,
            State {
                still_image: true,
                ..State::default()
            }
        ));
        assert!(session.observe(video, State::default()));
        assert_eq!(session.command(Action::Toggle).unwrap().id(), video);
    }

    #[test]
    fn track_numbers_are_local_to_a_load_and_rate_requests_are_bounded() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        session.observe(id, State::default());
        assert!(session.command(Action::CycleAudio).is_none());
        let mut state = State {
            audio: Some(AudioTrack {
                ordinal: 1,
                count: 1,
                revision: 1,
            }),
            ..State::default()
        };
        session.observe(id, state);
        assert!(session.command(Action::CycleAudio).is_none());
        state.audio = Some(AudioTrack {
            ordinal: 2,
            count: 2,
            revision: 2,
        });
        session.observe(id, state);
        assert_eq!(session.command(Action::CycleAudio).unwrap().id(), id);
        for (request, expected) in [(0, 25), (150, 150), (65535, 400)] {
            assert_eq!(
                session
                    .command(Action::SpeedPercent(request))
                    .unwrap()
                    .action(),
                Action::SpeedPercent(expected),
            );
        }
        assert_eq!(session.state().speed_percent, 100);
        let pitch = session.command(Action::PitchCorrection(false)).unwrap();
        assert_eq!(pitch.id(), id);
        assert_eq!(pitch.action(), Action::PitchCorrection(false));
        assert!(session.state().pitch_correction);
        state.pitch_correction = false;
        assert!(session.observe(id, state));
        assert!(!session.state().pitch_correction);
        session.begin().unwrap();
        assert!(!session.observe(id, state));
        assert_eq!(session.state().audio, None);
        assert!(session.state().pitch_correction);
    }

    #[test]
    fn eof_completes_progress_without_rewriting_the_source_clock() {
        let mut state = State {
            duration: Some(Duration::from_millis(7500)),
            position: Duration::from_millis(5950),
            ..State::default()
        };
        assert_eq!(state.timeline_position(), state.position);
        state.ended = true;
        assert_eq!(state.timeline_position(), Duration::from_millis(7500));
        assert_eq!(state.position, Duration::from_millis(5950));
        assert_eq!(
            state.jump("-1"),
            Some(Action::Seek(Duration::from_millis(4950)))
        );
        state.ended = false;
        state.position = Duration::from_millis(400);
        assert_eq!(state.timeline_position(), state.position);
        state.duration = None;
        state.ended = true;
        assert_eq!(state.timeline_position(), state.position);
    }

    #[test]
    fn subtitle_navigation_requires_a_playback_clock_without_moving_it_on_submission() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let action = Action::Subtitle(SubtitleAction::SeekLine {
            revision: 9,
            forward: true,
        });
        let mut state = State {
            paused: true,
            position: Duration::from_secs(2),
            ..State::default()
        };
        assert!(session.observe(id, state));
        assert!(session.command(action).is_none());
        state.duration = Some(Duration::from_secs(10));
        assert!(session.observe(id, state));
        assert_eq!(session.command(action).unwrap().action(), action);
        assert_eq!(session.state().position, Duration::from_secs(2));
        assert!(session.state().paused);
        state.duration = None;
        assert!(session.observe(id, state));
        assert!(session.command(action).is_none());
    }

    #[test]
    fn jump_requires_a_real_duration_and_does_not_optimistically_seek() {
        let mut state = State::default();
        assert_eq!(state.jump("45%"), None);
        state.duration = Some(Duration::from_secs(10));
        state.position = Duration::from_secs(3);
        for spec in ["00:06", "+3", "60%", "6.0"] {
            assert_eq!(state.jump(spec), Some(Action::Seek(Duration::from_secs(6))));
        }
        for bad in ["时间", "00:60", "10.001", "0x00", "NaN", "1e5"] {
            assert_eq!(state.jump(bad), None, "{bad}");
        }
        assert_eq!(state.jump("-30"), Some(Action::Seek(Duration::ZERO)));
        assert_eq!(state.position, Duration::from_secs(3));
    }

    #[test]
    fn generation_never_wraps_or_revives_a_closed_session() {
        let sequence = AtomicU64::new(u64::MAX - 1);
        assert!(next_seq(&sequence).is_some());
        assert!(next_seq(&sequence).is_none());
        let mut session = Session::default();
        let request = session.begin().unwrap();
        assert!(session.fail(request));
        assert!(session.close());
        assert!(session.begin().is_none());
    }

    #[test]
    fn input_is_bounded_and_cannot_advance_the_clock() {
        let mut session = Session::default();
        let id = session.begin().unwrap();
        assert!(session.command(Action::Toggle).is_none());
        assert!(session.observe(id, State::default()));
        assert!(session.command(Action::Seek(Duration::ZERO)).is_none());
        let end = Duration::from_secs(5);
        assert!(session.observe(
            id,
            State {
                duration: Some(end),
                ..State::default()
            }
        ));
        assert_eq!(
            session
                .command(Action::Seek(Duration::MAX))
                .unwrap()
                .action(),
            Action::Seek(end)
        );
        assert_eq!(
            session.command(Action::Volume(255)).unwrap().action(),
            Action::Volume(100)
        );
        assert_eq!(session.state().position, Duration::ZERO);
        assert!(session.observe(
            id,
            State {
                ended: true,
                ..session.state()
            }
        ));
        assert_eq!(
            session.command(Action::Toggle).unwrap().action(),
            Action::Replay
        );
        assert!(session.fail(id));
        assert!(!session.observe(id, State::default()));
        assert!(session.command(Action::Toggle).is_none());
    }
}
