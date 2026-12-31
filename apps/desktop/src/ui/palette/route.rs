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
    PrivateWindow,
    Fullscreen,
    Frameless,
    Palette,
    Settings,
    Preset,
    Scale(i8),
    Directory,
    Details,
    Trash,
    PhotoMark,
    Stats,
    Filmstrip,
    Slideshow,
    Subtitle,
    Marker,
    Screenshot,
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
            TogglePrivacyMode => Operation::PrivateWindow,
            ToggleFullscreen => Operation::Fullscreen,
            ToggleWindowFrame => Operation::Frameless,
            OpenPalette => Operation::Palette,
            OpenSettings => Operation::Settings,
            CyclePreset => Operation::Preset,
            UiSizeUp => Operation::Scale(1),
            UiSizeDown => Operation::Scale(-1),
            UiSizeReset => Operation::Scale(0),
            ToggleDirectory | PhotoGallery => Operation::Directory,
            ToggleInfo => Operation::Details,
            ToggleFilmstrip if self.owner.is_some() && state.still_image => Operation::Filmstrip,
            ToggleSlideshow | PhotoShuffle
                if self.owner.is_some() && state.still_image && queued =>
            {
                Operation::Slideshow
            }
            PhotoTrash if self.owner.is_some() && state.still_image => Operation::Trash,
            ClearPhotoRating | RatePhoto1 | RatePhoto2 | RatePhoto3 | RatePhoto4 | RatePhoto5
            | PhotoReject | PhotoUndo | PhotoRedo
                if self.owner.is_some()
                    && matches!(
                        player.phase(),
                        Phase::Playing | Phase::Paused | Phase::Ended
                    )
                    && state.still_image
                    && !state.animated_image
                    && !state.animation_failed =>
            {
                Operation::PhotoMark
            }
            ToggleStatsHud if self.owner.is_some() && self.content != Content::Idle => {
                Operation::Stats
            }
            Quit => Operation::Quit,
            OpenPrev | PhotoPrev if queued => Operation::Select(QueueStep::Previous),
            PhotoAdvance if self.owner.is_some() && state.can_toggle_animation() => {
                Perform(Action::Toggle)
            }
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
            ToggleSubs | CycleSub | SubSeekPrev | SubSeekNext | SubDelayBack | SubDelayForward
            | SubDelayReset | LoadSubtitle => Operation::Subtitle,
            TogglePause => Perform(Action::Toggle),
            TakeScreenshot if video => Operation::Screenshot,
            JumpToTime if timed => Operation::Jump,
            AddTimeMarker | PrevTimeMarker | NextTimeMarker if timed => Operation::Marker,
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
            ZoomIn if video => Perform(Action::Video(VideoAction::ZoomIn)),
            ZoomOut if video => Perform(Action::Video(VideoAction::ZoomOut)),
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
        assert!(
            target
                .plan(Command::TogglePrivacyMode, &player, 5)
                .is_none()
        );
    }

    #[test]
    fn cycling_presets_is_a_window_action_and_does_not_need_playback() {
        let mut player = Player::default();
        let target = Target {
            owner: None,
            content: Content::Idle,
        };
        assert!(matches!(
            target.plan(Command::CyclePreset, &player, 5),
            Some(Operation::Preset)
        ));
        assert_eq!(player.phase(), Phase::Empty);
        assert!(player.close());
        assert!(target.plan(Command::CyclePreset, &player, 5).is_none());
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
        assert!(matches!(
            idle.plan(TogglePrivacyMode, &player, 5),
            Some(Operation::PrivateWindow)
        ));
        for cmd in [
            SeekBack,
            JumpToTime,
            TogglePause,
            NextHighlight,
            OpenPrev,
            CycleAudio,
            PhotoTrash,
            TakeScreenshot,
            ToggleStatsHud,
        ] {
            assert!(idle.plan(cmd, &player, 5).is_none());
        }
        let id = player.open("sample".into()).unwrap().id();
        let video = Target {
            owner: Some(id),
            content: Content::Video,
        };
        assert!(video.plan(TogglePause, &player, 5).is_none());
        assert!(video.plan(TakeScreenshot, &player, 5).is_none());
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
        assert!(video.plan(PhotoTrash, &player, 5).is_none());
        assert!(matches!(
            video.plan(ZoomIn, &player, 5),
            Some(Operation::Perform(Action::Video(VideoAction::ZoomIn)))
        ));
        assert!(matches!(
            video.plan(ZoomOut, &player, 5),
            Some(Operation::Perform(Action::Video(VideoAction::ZoomOut)))
        ));
        assert!(matches!(
            video.plan(TakeScreenshot, &player, 5),
            Some(Operation::Screenshot)
        ));
        let audio = Target {
            content: Content::Audio,
            ..video
        };
        assert!(audio.plan(TakeScreenshot, &player, 5).is_none());
        assert!(matches!(
            video.plan(ToggleStatsHud, &player, 5),
            Some(Operation::Stats)
        ));
        assert!(matches!(
            video.plan(SpeedDown, &player, 5),
            Some(Operation::Perform(Action::SpeedPercent(95)))
        ));
        assert!(video.plan(PrevChapter, &player, 5).is_some());
        assert!(video.plan(NextChapter, &player, 5).is_none());
        assert!(video.plan(NextHighlight, &player, 5).is_none());
        assert!(video.plan(FrameForward, &player, 5).is_some());
        for command in [
            ToggleSubs,
            CycleSub,
            SubSeekPrev,
            SubSeekNext,
            SubDelayBack,
            SubDelayForward,
            SubDelayReset,
            LoadSubtitle,
        ] {
            assert!(matches!(
                video.plan(command, &player, 5),
                Some(Operation::Subtitle)
            ));
            assert!(idle.plan(command, &player, 5).is_none());
        }
        assert!(video.plan(ToggleFilmstrip, &player, 5).is_none());
        assert!(video.plan(ToggleSlideshow, &player, 5).is_none());
        assert!(video.plan(PhotoShuffle, &player, 5).is_none());
        state.ended = true;
        assert!(player.observe(id, state));
        assert!(video.plan(FrameForward, &player, 5).is_none());
        assert!(video.plan(FrameBack, &player, 5).is_some());
        player.open("sample".into()).unwrap();
        assert!(video.plan(CycleAspect, &player, 5).is_none());
        assert!(video.plan(AddTimeMarker, &player, 5).is_none());
        assert!(video.plan(TakeScreenshot, &player, 5).is_none());
    }

    #[test]
    fn photo_marks_are_native_but_never_follow_an_unconfirmed_or_replaced_frame() {
        use Command::*;
        let mut player = Player::default();
        let id = player.open("still.jpg".into()).unwrap().id();
        let target = Target {
            owner: Some(id),
            content: Content::Image,
        };
        let commands = [
            RatePhoto1,
            RatePhoto2,
            RatePhoto3,
            RatePhoto4,
            RatePhoto5,
            ClearPhotoRating,
            PhotoReject,
            PhotoUndo,
            PhotoRedo,
        ];
        let available = |player: &Player, cmd| {
            matches!(target.plan(cmd, player, 5), Some(Operation::PhotoMark))
        };
        assert!(!commands.into_iter().any(|cmd| available(&player, cmd)));
        let still = State {
            still_image: true,
            ..State::default()
        };
        assert!(player.observe(id, still));
        assert!(commands.into_iter().all(|cmd| available(&player, cmd)));
        assert!(target.plan(PhotoCompare, &player, 5).is_none());
        assert!(player.observe(
            id,
            State {
                animated_image: true,
                ..still
            }
        ));
        assert!(!commands.into_iter().any(|cmd| available(&player, cmd)));
        let newer = player.open("still.jpg".into()).unwrap().id();
        assert!(player.observe(newer, still));
        assert!(!commands.into_iter().any(|cmd| available(&player, cmd)));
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
        assert!(matches!(
            photo.plan(ToggleFilmstrip, &player, 1),
            Some(Operation::Filmstrip)
        ));
        for cmd in [ToggleSlideshow, PhotoShuffle] {
            assert!(matches!(
                photo.plan(cmd, &player, 1),
                Some(Operation::Slideshow)
            ));
        }
        assert!(photo.plan(LoadSubtitle, &player, 1).is_none());
        assert!(photo.plan(TakeScreenshot, &player, 1).is_none());
        assert!(photo.plan(AddTimeMarker, &player, 1).is_none());
        assert!(photo.plan(TogglePause, &player, 1).is_none());
        assert!(matches!(
            photo.plan(PhotoAdvance, &player, 1),
            Some(Operation::Select(QueueStep::Next))
        ));
        for paused in [false, true] {
            assert!(player.observe(
                id,
                State {
                    still_image: true,
                    animated_image: true,
                    paused,
                    ..State::default()
                }
            ));
            assert!(matches!(
                photo.plan(PhotoAdvance, &player, 1),
                Some(Operation::Perform(Action::Toggle))
            ));
            assert!(matches!(
                photo.plan(PhotoNext, &player, 1),
                Some(Operation::Select(QueueStep::Next))
            ));
        }
        assert!(photo.plan(CycleAspect, &player, 1).is_none());
        assert_eq!(player.queue_target(), Some(0));
        assert!(player.is_current(id));
        assert!(matches!(
            photo.plan(PhotoTrash, &player, 1),
            Some(Operation::Trash)
        ));
        player.open("different.png".into()).unwrap();
        assert!(photo.plan(PhotoTrash, &player, 1).is_none());
        assert!(photo.plan(ToggleStatsHud, &player, 1).is_none());
    }

    #[test]
    fn time_markers_need_the_current_audio_or_video_and_a_confirmed_duration() {
        for content in [Content::Audio, Content::Video] {
            let mut player = Player::default();
            let id = player.open("media".into()).unwrap().id();
            let target = Target {
                owner: Some(id),
                content,
            };
            let commands = [
                Command::AddTimeMarker,
                Command::PrevTimeMarker,
                Command::NextTimeMarker,
            ];
            let available = |player: &Player, cmd| {
                matches!(target.plan(cmd, player, 5), Some(Operation::Marker))
            };
            assert!(!commands.into_iter().any(|cmd| available(&player, cmd)));
            for duration in [None, Some(Duration::ZERO), Some(Duration::from_secs(90))] {
                assert!(player.observe(
                    id,
                    State {
                        duration,
                        ..State::default()
                    }
                ));
                for cmd in commands {
                    assert_eq!(
                        available(&player, cmd),
                        duration.is_some_and(|d| !d.is_zero())
                    );
                }
            }
            player.open("other".into()).unwrap();
            assert!(!commands.into_iter().any(|cmd| available(&player, cmd)));
        }
    }

    #[test]
    fn scaling_is_available_without_media() {
        let target = Target {
            owner: None,
            content: Content::Idle,
        };
        let player = Player::default();
        for (cmd, direction) in [
            (Command::UiSizeUp, 1),
            (Command::UiSizeDown, -1),
            (Command::UiSizeReset, 0),
        ] {
            assert!(matches!(target.plan(cmd,&player,5),Some(Operation::Scale(n)) if n==direction));
        }
    }
}
