//! No window mutation or command allocation during search and preview.
use iris_app::{
    AbLoop, Action, LoadId, Phase, Player, QueueStep, VideoAction,
    shortcuts::{Command, Content},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Target {
    pub owner: Option<LoadId>,
    pub content: Content,
}

pub(super) enum Operation {
    Perform(Action),
    Select(QueueStep),
    CycleMode,
    ToggleLoop,
    Choose { folder: bool },
    Window,
    Fullscreen,
    Palette,
    Settings,
    Directory,
    Details,
    Jump,
    Quit,
}

impl Target {
    pub(super) fn current(self, owner: Option<LoadId>, content: Content) -> bool {
        self.owner == owner && self.content == content
    }

    // A still-mounted row can outlive a track change or an EOF transition.
    pub(super) fn plan(self, cmd: Command, player: &Player, step: i16) -> Option<Operation> {
        use Command::*;
        use Operation::Perform;
        if player.phase() == Phase::Closed
            || !cmd.applies(self.content)
            || self.owner.is_some_and(|id| !player.is_current(id))
        {
            return None;
        }
        let queued = player.queue_target().is_some();
        let state = player.state();
        let timed = state.duration.is_some_and(|d| !d.is_zero());
        let video = self.content == Content::Video;
        Some(match cmd {
            OpenFile | OpenFolder => Operation::Choose {
                folder: cmd == OpenFolder,
            },
            NewWindow => Operation::Window,
            ToggleFullscreen => Operation::Fullscreen,
            OpenPalette => Operation::Palette,
            OpenSettings => Operation::Settings,
            ToggleDirectory | PhotoGallery => Operation::Directory,
            ToggleInfo => Operation::Details,
            Quit => Operation::Quit,
            OpenPrev | PhotoPrev if queued => Operation::Select(QueueStep::Previous),
            OpenNext | PhotoNext | PhotoAdvance if queued => Operation::Select(QueueStep::Next),
            _ if !matches!(
                player.phase(),
                Phase::Playing | Phase::Paused | Phase::Ended
            ) || self.owner.is_none()
                || state.still_image
                || !matches!(self.content, Content::Video | Content::Audio) =>
            {
                return None;
            }
            TogglePause => Perform(Action::Toggle),
            JumpToTime if timed => Operation::Jump,
            SeekBack if timed => Perform(Action::SeekBy(-5)),
            SeekForward if timed => Perform(Action::SeekBy(5)),
            SeekBackLarge if timed => Perform(Action::SeekBy(-30)),
            SeekForwardLarge if timed => Perform(Action::SeekBy(30)),
            FrameBack if state.can_step_frames => Perform(Action::FrameBack),
            FrameForward if state.can_step_frames && !state.ended => Perform(Action::FrameForward),
            PrevChapter if state.chapter.is_some() => Perform(Action::PrevChapter),
            NextChapter if state.chapter.is_some_and(|c| c.ordinal < c.count) => {
                Perform(Action::NextChapter)
            }
            CycleAbLoop if timed && (state.can_step_frames || state.audio.is_some()) => {
                Perform(Action::CycleAbLoop)
            }
            ClearAbLoop if timed || state.ab_loop != AbLoop::Off => Perform(Action::ClearAbLoop),
            ToggleMute => Perform(player.toggle_mute()),
            CycleAudio if state.audio.is_some_and(|a| a.count > 1) => Perform(Action::CycleAudio),
            VolumeUp => Perform(player.adjust_volume(5)),
            VolumeDown => Perform(player.adjust_volume(-5)),
            AudioDelayBack => Perform(player.adjust_audio_delay(-50)),
            AudioDelayForward => Perform(player.adjust_audio_delay(50)),
            AudioDelayReset => Perform(Action::AudioDelayMs(0)),
            SpeedUp => Perform(player.adjust_speed(step)),
            SpeedDown => Perform(player.adjust_speed(-step)),
            ResetSpeed => Perform(Action::SpeedPercent(100)),
            CyclePlaybackMode if queued => Operation::CycleMode,
            ToggleLoop if queued => Operation::ToggleLoop,
            CycleAspect if video => Perform(Action::Video(VideoAction::CycleAspect)),
            RotateCw if video => Perform(Action::Video(VideoAction::RotateClockwise)),
            RotateCcw if video => Perform(Action::Video(VideoAction::RotateCounterclockwise)),
            ToggleHflip if video => Perform(Action::Video(VideoAction::FlipHorizontal)),
            ToggleVflip if video => Perform(Action::Video(VideoAction::FlipVertical)),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::{Chapter, State};
    use std::time::Duration;

    #[test]
    fn a_late_activation_cannot_cross_loads_or_content_classes() {
        let mut player = Player::default();
        let owner = Some(player.open("one".into()).unwrap().id());
        let target = Target {
            owner,
            content: Content::Video,
        };
        let newer = Some(player.open("one".into()).unwrap().id());
        assert!(!target.current(newer, Content::Video));
        assert!(!target.current(owner, Content::Audio));
        assert!(target.current(owner, Content::Video));
        assert!(!target.current(None, Content::Video));
    }

    #[test]
    fn search_must_not_create_playback_or_expose_pending_extensions() {
        use Command::*;
        let mut player = Player::default();
        let idle = Target {
            owner: None,
            content: Content::Idle,
        };
        for cmd in [OpenSettings, OpenPalette, OpenFolder, OpenFile, NewWindow] {
            assert!(idle.plan(cmd, &player, 5).is_some());
        }
        for cmd in [
            SeekBack,
            JumpToTime,
            TogglePause,
            NextHighlight,
            OpenPrev,
            CycleAudio,
        ] {
            assert!(idle.plan(cmd, &player, 5).is_none());
        }
        let id = player.open("sample".into()).unwrap().id();
        let video = Target {
            owner: Some(id),
            content: Content::Video,
        };
        assert!(video.plan(TogglePause, &player, 5).is_none());
        let mut state = State {
            duration: Some(Duration::from_secs(42)),
            chapter: Some(Chapter {
                ordinal: 2,
                count: 2,
            }),
            can_step_frames: true,
            ..State::default()
        };
        assert!(player.observe(id, state));
        assert!(matches!(
            video.plan(SpeedDown, &player, 5),
            Some(Operation::Perform(Action::SpeedPercent(95)))
        ));
        assert!(video.plan(PrevChapter, &player, 5).is_some());
        assert!(video.plan(NextChapter, &player, 5).is_none());
        assert!(video.plan(NextHighlight, &player, 5).is_none());
        assert!(video.plan(FrameForward, &player, 5).is_some());
        state.ended = true;
        assert!(player.observe(id, state));
        assert!(video.plan(FrameForward, &player, 5).is_none());
        assert!(video.plan(FrameBack, &player, 5).is_some());
        player.open("sample".into()).unwrap();
        assert!(video.plan(CycleAspect, &player, 5).is_none());
    }

    #[test]
    fn browsing_commands_does_not_move_the_queue_or_retarget_image_shortcuts() {
        use Command::*;
        use iris_app::{LocalBatch, LocalInput};
        let batch = LocalBatch::route(
            ["first.png", "second.png"].map(|name| LocalInput::File(name.into())),
        );
        let mut player = Player::default();
        let id = player.open_batch(&batch, 0).unwrap().id();
        assert!(player.observe(
            id,
            State {
                still_image: true,
                ..State::default()
            }
        ));
        let photo = Target {
            owner: Some(id),
            content: Content::Image,
        };
        assert!(matches!(
            photo.plan(OpenFolder, &player, 1),
            Some(Operation::Choose { folder: true })
        ));
        assert!(matches!(
            photo.plan(PhotoNext, &player, 1),
            Some(Operation::Select(QueueStep::Next))
        ));
        assert!(matches!(
            photo.plan(PhotoPrev, &player, 1),
            Some(Operation::Select(QueueStep::Previous))
        ));
        assert!(photo.plan(TogglePause, &player, 1).is_none());
        assert!(photo.plan(CycleAspect, &player, 1).is_none());
        assert_eq!(player.queue_target(), Some(0));
        assert!(player.is_current(id));
    }
}
