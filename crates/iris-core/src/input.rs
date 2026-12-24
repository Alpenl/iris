//! Pointer policy mirrors keyboard contexts; controls stop events before the viewport.
use crate::library::Kind;
use crate::settings::{MouseAction, SideButtonsMode, VideoWheel, WheelAction};

#[derive(Clone, Copy, Debug)]
pub struct InputContext {
    pub media: Option<Kind>,
    pub zoomed: bool,
    pub overlay: bool,
    pub video_wheel: VideoWheel,
    pub ctrl_wheel: WheelAction,
    pub shift_wheel: WheelAction,
    pub middle_click: MouseAction,
    pub video_double_click: MouseAction,
    pub side_buttons: SideButtonsMode,
    pub single_click_pause: bool,
    pub photo_double_click_actual: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum PointerInput {
    Wheel { delta: f64, ctrl: bool, shift: bool },
    Pinch(f64),
    SingleClick,
    DoubleClick,
    MiddleClick,
    SideBack,
    SideForward,
    BeginDrag,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerCommand {
    Zoom(f64),
    VolumeBy(f64),
    /// Relative seek direction/magnitude (`+1.0` = forward one step, `-1.0` = backward one step).
    SeekStep(f64),
    /// Relative playback speed step (`+1` faster, `-1` slower).
    SpeedStep(i32),
    TogglePlayback,
    ToggleFullscreen,
    ToggleMute,
    ToggleAlwaysOnTop,
    OpenPalette,
    OpenFile,
    OpenPrevMedia,
    OpenNextMedia,
    ToggleActualAtCursor,
    BeginPan,
    CloseOverlay,
}

fn map_mouse_action(action: MouseAction) -> Option<PointerCommand> {
    match action {
        MouseAction::None => None,
        MouseAction::TogglePlayback => Some(PointerCommand::TogglePlayback),
        MouseAction::ToggleFullscreen => Some(PointerCommand::ToggleFullscreen),
        MouseAction::ToggleMute => Some(PointerCommand::ToggleMute),
        MouseAction::ToggleAlwaysOnTop => Some(PointerCommand::ToggleAlwaysOnTop),
        MouseAction::OpenPalette => Some(PointerCommand::OpenPalette),
        MouseAction::OpenFile => Some(PointerCommand::OpenFile),
    }
}

fn map_wheel_action(
    action: WheelAction,
    delta: f64,
    media: Option<Kind>,
) -> Option<PointerCommand> {
    match action {
        WheelAction::None => None,
        WheelAction::Zoom if matches!(media, Some(Kind::Photo | Kind::Video)) => {
            Some(PointerCommand::Zoom(delta))
        }
        WheelAction::Volume if matches!(media, Some(Kind::Video | Kind::Audio)) => {
            Some(PointerCommand::VolumeBy(delta))
        }
        WheelAction::Seek if matches!(media, Some(Kind::Video | Kind::Audio)) => {
            Some(PointerCommand::SeekStep(delta))
        }
        WheelAction::Speed if matches!(media, Some(Kind::Video | Kind::Audio)) => {
            let dir = if delta > 0. {
                1
            } else if delta < 0. {
                -1
            } else {
                0
            };
            (dir != 0).then_some(PointerCommand::SpeedStep(dir))
        }
        _ => None,
    }
}

pub fn resolve_pointer_input(input: PointerInput, context: InputContext) -> Option<PointerCommand> {
    if matches!(input, PointerInput::Wheel { delta, .. } | PointerInput::Pinch(delta) if !delta.is_finite())
    {
        return None;
    }
    if context.overlay {
        return match input {
            PointerInput::SingleClick
            | PointerInput::DoubleClick
            | PointerInput::MiddleClick
            | PointerInput::BeginDrag => Some(PointerCommand::CloseOverlay),
            _ => None,
        };
    }
    match input {
        PointerInput::Pinch(delta) if matches!(context.media, Some(Kind::Photo | Kind::Video)) => {
            Some(PointerCommand::Zoom(delta))
        }
        PointerInput::Wheel { delta, ctrl, shift } => {
            if ctrl {
                return map_wheel_action(context.ctrl_wheel, delta, context.media);
            }
            if shift {
                return map_wheel_action(context.shift_wheel, delta, context.media);
            }
            if context.media == Some(Kind::Photo) {
                return Some(PointerCommand::Zoom(delta));
            }
            if matches!(context.media, Some(Kind::Video | Kind::Audio)) {
                return match context.video_wheel {
                    VideoWheel::Volume => Some(PointerCommand::VolumeBy(delta)),
                    VideoWheel::Seek => Some(PointerCommand::SeekStep(delta)),
                    VideoWheel::Speed => {
                        let dir = if delta > 0. {
                            1
                        } else if delta < 0. {
                            -1
                        } else {
                            0
                        };
                        (dir != 0).then_some(PointerCommand::SpeedStep(dir))
                    }
                    VideoWheel::None => None,
                };
            }
            None
        }
        PointerInput::MiddleClick => map_mouse_action(context.middle_click),
        PointerInput::SideBack => match context.side_buttons {
            SideButtonsMode::MediaPrevNext => Some(PointerCommand::OpenPrevMedia),
            SideButtonsMode::SeekStep
                if matches!(context.media, Some(Kind::Video | Kind::Audio)) =>
            {
                Some(PointerCommand::SeekStep(-1.0))
            }
            SideButtonsMode::VolumeStep
                if matches!(context.media, Some(Kind::Video | Kind::Audio)) =>
            {
                Some(PointerCommand::VolumeBy(-5.0))
            }
            _ => None,
        },
        PointerInput::SideForward => match context.side_buttons {
            SideButtonsMode::MediaPrevNext => Some(PointerCommand::OpenNextMedia),
            SideButtonsMode::SeekStep
                if matches!(context.media, Some(Kind::Video | Kind::Audio)) =>
            {
                Some(PointerCommand::SeekStep(1.0))
            }
            SideButtonsMode::VolumeStep
                if matches!(context.media, Some(Kind::Video | Kind::Audio)) =>
            {
                Some(PointerCommand::VolumeBy(5.0))
            }
            _ => None,
        },
        PointerInput::DoubleClick
            if context.media == Some(Kind::Photo) && context.photo_double_click_actual =>
        {
            Some(PointerCommand::ToggleActualAtCursor)
        }
        PointerInput::DoubleClick => map_mouse_action(context.video_double_click),
        PointerInput::SingleClick
            if matches!(context.media, Some(Kind::Video | Kind::Audio))
                && context.single_click_pause =>
        {
            Some(PointerCommand::TogglePlayback)
        }
        PointerInput::BeginDrag
            if matches!(context.media, Some(Kind::Photo | Kind::Video)) && context.zoomed =>
        {
            Some(PointerCommand::BeginPan)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(media: Option<Kind>) -> InputContext {
        InputContext {
            media,
            zoomed: false,
            overlay: false,
            video_wheel: VideoWheel::Volume,
            ctrl_wheel: WheelAction::Zoom,
            shift_wheel: WheelAction::Seek,
            middle_click: MouseAction::ToggleFullscreen,
            video_double_click: MouseAction::ToggleFullscreen,
            side_buttons: SideButtonsMode::MediaPrevNext,
            single_click_pause: true,
            photo_double_click_actual: true,
        }
    }

    #[test]
    fn overlay_closes_on_click_and_drag_but_ignores_wheel_and_pinch() {
        let mut c = ctx(Some(Kind::Video));
        c.overlay = true;
        assert_eq!(
            resolve_pointer_input(PointerInput::SingleClick, c),
            Some(PointerCommand::CloseOverlay)
        );
        assert_eq!(
            resolve_pointer_input(PointerInput::DoubleClick, c),
            Some(PointerCommand::CloseOverlay)
        );
        assert_eq!(
            resolve_pointer_input(PointerInput::MiddleClick, c),
            Some(PointerCommand::CloseOverlay)
        );
        assert_eq!(
            resolve_pointer_input(PointerInput::BeginDrag, c),
            Some(PointerCommand::CloseOverlay)
        );
        assert!(
            resolve_pointer_input(
                PointerInput::Wheel {
                    delta: 1.0,
                    ctrl: false,
                    shift: false
                },
                c
            )
            .is_none()
        );
        assert!(resolve_pointer_input(PointerInput::Pinch(0.5), c).is_none());
    }

    #[test]
    fn video_and_audio_pointer_policies_respect_all_wheel_and_button_settings() {
        for kind in [Kind::Video, Kind::Audio] {
            let mut c = ctx(Some(kind));
            assert_eq!(
                resolve_pointer_input(PointerInput::SingleClick, c),
                Some(PointerCommand::TogglePlayback)
            );
            assert_eq!(
                resolve_pointer_input(PointerInput::DoubleClick, c),
                Some(PointerCommand::ToggleFullscreen)
            );
            assert_eq!(
                resolve_pointer_input(PointerInput::MiddleClick, c),
                Some(PointerCommand::ToggleFullscreen)
            );
            assert_eq!(
                resolve_pointer_input(PointerInput::SideBack, c),
                Some(PointerCommand::OpenPrevMedia)
            );
            assert_eq!(
                resolve_pointer_input(PointerInput::SideForward, c),
                Some(PointerCommand::OpenNextMedia)
            );
            assert_eq!(
                resolve_pointer_input(
                    PointerInput::Wheel {
                        delta: 5.0,
                        ctrl: false,
                        shift: false
                    },
                    c
                ),
                Some(PointerCommand::VolumeBy(5.0))
            );
            assert_eq!(
                resolve_pointer_input(
                    PointerInput::Wheel {
                        delta: 1.0,
                        ctrl: false,
                        shift: true
                    },
                    c
                ),
                Some(PointerCommand::SeekStep(1.0))
            );

            c.video_wheel = VideoWheel::Speed;
            assert_eq!(
                resolve_pointer_input(
                    PointerInput::Wheel {
                        delta: 1.0,
                        ctrl: false,
                        shift: false
                    },
                    c
                ),
                Some(PointerCommand::SpeedStep(1))
            );
            c.side_buttons = SideButtonsMode::SeekStep;
            assert_eq!(
                resolve_pointer_input(PointerInput::SideBack, c),
                Some(PointerCommand::SeekStep(-1.0))
            );
            c.middle_click = MouseAction::ToggleMute;
            assert_eq!(
                resolve_pointer_input(PointerInput::MiddleClick, c),
                Some(PointerCommand::ToggleMute)
            );
            c.single_click_pause = false;
            c.video_wheel = VideoWheel::None;
            assert!(resolve_pointer_input(PointerInput::SingleClick, c).is_none());
            assert!(
                resolve_pointer_input(
                    PointerInput::Wheel {
                        delta: 5.0,
                        ctrl: false,
                        shift: false
                    },
                    c
                )
                .is_none()
            );
        }
    }

    #[test]
    fn photo_pointer_policies_handle_zoom_pan_pinch_and_double_click() {
        let mut c = ctx(Some(Kind::Photo));
        assert_eq!(
            resolve_pointer_input(
                PointerInput::Wheel {
                    delta: 0.25,
                    ctrl: false,
                    shift: false
                },
                c
            ),
            Some(PointerCommand::Zoom(0.25))
        );
        assert_eq!(
            resolve_pointer_input(PointerInput::Pinch(0.5), c),
            Some(PointerCommand::Zoom(0.5))
        );
        assert_eq!(
            resolve_pointer_input(PointerInput::DoubleClick, c),
            Some(PointerCommand::ToggleActualAtCursor)
        );
        assert!(resolve_pointer_input(PointerInput::SingleClick, c).is_none());
        assert!(resolve_pointer_input(PointerInput::BeginDrag, c).is_none());

        c.zoomed = true;
        assert_eq!(
            resolve_pointer_input(PointerInput::BeginDrag, c),
            Some(PointerCommand::BeginPan)
        );

        c.photo_double_click_actual = false;
        assert_eq!(
            resolve_pointer_input(PointerInput::DoubleClick, c),
            Some(PointerCommand::ToggleFullscreen)
        );
    }

    #[test]
    fn zoomed_video_supports_drag_pan_parity_while_unzoomed_and_audio_do_not() {
        let mut video = ctx(Some(Kind::Video));
        assert!(resolve_pointer_input(PointerInput::BeginDrag, video).is_none());
        video.zoomed = true;
        assert_eq!(
            resolve_pointer_input(PointerInput::BeginDrag, video),
            Some(PointerCommand::BeginPan)
        );

        let mut audio = ctx(Some(Kind::Audio));
        audio.zoomed = true;
        assert!(resolve_pointer_input(PointerInput::BeginDrag, audio).is_none());
    }

    #[test]
    fn empty_viewport_honors_double_click_and_middle_click() {
        let c = ctx(None);
        assert_eq!(
            resolve_pointer_input(PointerInput::DoubleClick, c),
            Some(PointerCommand::ToggleFullscreen)
        );
        assert_eq!(
            resolve_pointer_input(PointerInput::MiddleClick, c),
            Some(PointerCommand::ToggleFullscreen)
        );
        assert!(resolve_pointer_input(PointerInput::SingleClick, c).is_none());
        assert!(
            resolve_pointer_input(
                PointerInput::Wheel {
                    delta: 1.0,
                    ctrl: false,
                    shift: false
                },
                c
            )
            .is_none()
        );
    }

    #[test]
    fn double_click_open_file_resolves_for_video_empty_and_respects_photo_toggle() {
        let mut video = ctx(Some(Kind::Video));
        video.video_double_click = MouseAction::OpenFile;
        assert_eq!(
            resolve_pointer_input(PointerInput::DoubleClick, video),
            Some(PointerCommand::OpenFile)
        );

        let mut empty = ctx(None);
        empty.video_double_click = MouseAction::OpenFile;
        empty.middle_click = MouseAction::OpenFile;
        assert_eq!(
            resolve_pointer_input(PointerInput::DoubleClick, empty),
            Some(PointerCommand::OpenFile)
        );
        assert_eq!(
            resolve_pointer_input(PointerInput::MiddleClick, empty),
            Some(PointerCommand::OpenFile)
        );

        let mut photo = ctx(Some(Kind::Photo));
        photo.video_double_click = MouseAction::OpenFile;
        assert_eq!(
            resolve_pointer_input(PointerInput::DoubleClick, photo),
            Some(PointerCommand::ToggleActualAtCursor)
        );

        photo.photo_double_click_actual = false;
        assert_eq!(
            resolve_pointer_input(PointerInput::DoubleClick, photo),
            Some(PointerCommand::OpenFile)
        );
    }

    #[test]
    fn non_finite_wheel_and_pinch_deltas_are_ignored() {
        let context = ctx(Some(Kind::Video));
        for input in [
            PointerInput::Wheel {
                delta: f64::NAN,
                ctrl: false,
                shift: false,
            },
            PointerInput::Wheel {
                delta: f64::INFINITY,
                ctrl: true,
                shift: false,
            },
            PointerInput::Pinch(f64::NEG_INFINITY),
        ] {
            assert_eq!(resolve_pointer_input(input, context), None);
        }
    }

    #[test]
    fn modifier_wheel_bindings_cover_all_actions_and_media_kinds() {
        for (action, video_pos, video_neg, audio_pos, photo_pos) in [
            (
                WheelAction::Zoom,
                Some(PointerCommand::Zoom(0.25)),
                Some(PointerCommand::Zoom(-0.25)),
                None,
                Some(PointerCommand::Zoom(0.25)),
            ),
            (
                WheelAction::Volume,
                Some(PointerCommand::VolumeBy(0.25)),
                Some(PointerCommand::VolumeBy(-0.25)),
                Some(PointerCommand::VolumeBy(0.25)),
                None,
            ),
            (
                WheelAction::Seek,
                Some(PointerCommand::SeekStep(0.25)),
                Some(PointerCommand::SeekStep(-0.25)),
                Some(PointerCommand::SeekStep(0.25)),
                None,
            ),
            (
                WheelAction::Speed,
                Some(PointerCommand::SpeedStep(1)),
                Some(PointerCommand::SpeedStep(-1)),
                Some(PointerCommand::SpeedStep(1)),
                None,
            ),
            (WheelAction::None, None, None, None, None),
        ] {
            for (is_ctrl, is_shift) in [(true, false), (false, true)] {
                let mut c = ctx(Some(Kind::Video));
                if is_ctrl {
                    c.ctrl_wheel = action;
                } else {
                    c.shift_wheel = action;
                }
                assert_eq!(
                    resolve_pointer_input(
                        PointerInput::Wheel {
                            delta: 0.25,
                            ctrl: is_ctrl,
                            shift: is_shift,
                        },
                        c
                    ),
                    video_pos
                );
                assert_eq!(
                    resolve_pointer_input(
                        PointerInput::Wheel {
                            delta: -0.25,
                            ctrl: is_ctrl,
                            shift: is_shift,
                        },
                        c
                    ),
                    video_neg
                );
                c.media = Some(Kind::Audio);
                assert_eq!(
                    resolve_pointer_input(
                        PointerInput::Wheel {
                            delta: 0.25,
                            ctrl: is_ctrl,
                            shift: is_shift,
                        },
                        c
                    ),
                    audio_pos
                );
                c.media = Some(Kind::Photo);
                assert_eq!(
                    resolve_pointer_input(
                        PointerInput::Wheel {
                            delta: 0.25,
                            ctrl: is_ctrl,
                            shift: is_shift,
                        },
                        c
                    ),
                    photo_pos
                );
                c.media = None;
                assert_eq!(
                    resolve_pointer_input(
                        PointerInput::Wheel {
                            delta: 0.25,
                            ctrl: is_ctrl,
                            shift: is_shift,
                        },
                        c
                    ),
                    None
                );
            }
        }

        // Ctrl takes precedence over Shift when both modifiers are held.
        let mut both = ctx(Some(Kind::Video));
        both.ctrl_wheel = WheelAction::Zoom;
        both.shift_wheel = WheelAction::Volume;
        assert_eq!(
            resolve_pointer_input(
                PointerInput::Wheel {
                    delta: 0.25,
                    ctrl: true,
                    shift: true,
                },
                both
            ),
            Some(PointerCommand::Zoom(0.25))
        );
    }
}
