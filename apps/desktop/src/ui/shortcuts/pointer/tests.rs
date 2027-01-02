use super::*;
use gpui::{Modifiers, point, px};
use iris_app::{Player, shortcuts::GestureAction::*};

fn target(player: &mut Player) -> Target {
    Target {
        owner: player.open("clip".into()).unwrap().id(),
        content: Content::Video,
    }
}

fn assigned(gesture: Gesture, action: GestureAction) -> Keymap {
    let mut map = Keymap::default();
    map.confirm(
        map.edit_gesture(Content::Video, gesture, Some(action))
            .unwrap(),
    )
    .unwrap();
    map
}

fn click(button: MouseButton, click_count: usize) -> (MouseDownEvent, MouseUpEvent) {
    (
        MouseDownEvent {
            button,
            click_count,
            ..Default::default()
        },
        MouseUpEvent {
            button,
            click_count,
            ..Default::default()
        },
    )
}

#[test]
fn only_a_matching_stage_press_can_mute_or_move_to_another_item() {
    let mut player = Player::default();
    let first = target(&mut player);
    let next = target(&mut player);
    let mut keys = super::super::WindowKeys::default();
    let map = assigned(Gesture::Middle, Mute);
    let (down, up) = click(MouseButton::Middle, 1);
    keys.pointer.down(first, &map, &down);
    assert_eq!(keys.pointer.up(next, &map, &up), None);
    assert_eq!(keys.pointer.up(first, &map, &up), None);
    keys.pointer.down(next, &map, &down);
    keys.clear(); // Also used on deactivation, hide, retire and close.
    assert_eq!(keys.pointer.up(next, &map, &up), None);
    keys.pointer.down(next, &map, &down);
    assert_eq!(keys.pointer.up(next, &map, &up), Some(Command::ToggleMute));
    assert_eq!(keys.pointer.up(next, &map, &up), None);
    let map = assigned(Gesture::SideButtons, Media);
    for (direction, command) in [
        (NavigationDirection::Back, Command::OpenPrev),
        (NavigationDirection::Forward, Command::OpenNext),
    ] {
        let (down, up) = click(MouseButton::Navigate(direction), 1);
        keys.pointer.down(next, &map, &down);
        assert_eq!(keys.pointer.up(next, &map, &up), Some(command));
    }
}

#[test]
fn first_mouse_rebound_actions_modifiers_and_drag_do_not_commit() {
    let mut player = Player::default();
    let current = target(&mut player);
    let map = assigned(Gesture::Middle, Mute);
    let mut pointer = Pointer::default();
    let (mut down, mut up) = click(MouseButton::Middle, 1);
    down.first_mouse = true;
    pointer.down(current, &map, &down);
    assert_eq!(pointer.up(current, &map, &up), None);
    down.first_mouse = false;
    pointer.down(current, &map, &down);
    assert_eq!(
        pointer.up(current, &assigned(Gesture::Middle, Fullscreen), &up),
        None
    );
    pointer.down(current, &map, &down);
    pointer.moved(&MouseMoveEvent {
        position: point(px(45.), px(0.)),
        ..Default::default()
    });
    assert_eq!(pointer.up(current, &map, &up), None);
    pointer.down(current, &map, &down);
    up.modifiers.control = true;
    assert_eq!(pointer.up(current, &map, &up), None);
}

#[test]
fn a_double_click_needs_both_clicks_on_this_load() {
    let mut player = Player::default();
    let first = target(&mut player);
    let next = target(&mut player);
    let mut pointer = Pointer::default();
    let map = assigned(Gesture::DoubleClick, Fullscreen);
    let (d1, u1) = click(MouseButton::Left, 1);
    let (d2, u2) = click(MouseButton::Left, 2);
    pointer.down(first, &map, &d1);
    assert_eq!(pointer.up(first, &map, &u1), None);
    pointer.down(next, &map, &d2);
    assert_eq!(pointer.up(next, &map, &u2), None);
    pointer.down(next, &map, &d1);
    assert_eq!(pointer.up(next, &map, &u1), None);
    pointer.down(next, &map, &d2);
    assert_eq!(pointer.up(next, &map, &u2), Some(Command::ToggleFullscreen));
}

#[test]
fn wheel_notches_respect_shift_axis_and_ignore_ambiguous_modifiers_and_touch() {
    let mut player = Player::default();
    let current = target(&mut player);
    let mut pointer = Pointer::default();
    let map = assigned(Gesture::ShiftWheel, Seek);
    let mut event = ScrollEvent {
        delta: ScrollDelta::Lines(point(-3., 0.)),
        modifiers: Modifiers {
            shift: true,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        pointer.wheel(current, &map, &event),
        Some(Command::SeekBack)
    );
    event.modifiers.control = true;
    assert_eq!(pointer.wheel(current, &map, &event), None);
    event.modifiers.shift = false;
    event.delta = ScrollDelta::Lines(point(0., 2.));
    let map = assigned(Gesture::ControlWheel, Speed);
    assert_eq!(pointer.wheel(current, &map, &event), Some(Command::SpeedUp));
    event.source = ScrollSource::Touch;
    assert_eq!(pointer.wheel(current, &map, &event), None);
    event.source = ScrollSource::Pointer;
    event.touch_phase = TouchPhase::Cancelled;
    assert_eq!(pointer.wheel(current, &map, &event), None);
    event.touch_phase = TouchPhase::Moved;
    event.delta = ScrollDelta::Lines(point(0., f32::NAN));
    assert_eq!(pointer.wheel(current, &map, &event), None);
}

#[test]
fn a_trackpad_swipe_is_one_step_only_after_uncancelled_release_on_the_same_target() {
    let mut player = Player::default();
    let current = target(&mut player);
    let next = target(&mut player);
    let mut pointer = Pointer::default();
    let map = assigned(Gesture::Wheel, Volume);
    let event = |touch_phase| ScrollEvent {
        delta: ScrollDelta::Pixels(point(px(0.), px(25.))),
        touch_phase,
        ..Default::default()
    };
    for (end, result) in [(current, Some(Command::VolumeUp)), (next, None)] {
        assert_eq!(
            pointer.wheel(current, &map, &event(TouchPhase::Started)),
            None
        );
        assert_eq!(
            pointer.wheel(current, &map, &event(TouchPhase::Moved)),
            None
        );
        assert_eq!(pointer.wheel(end, &map, &event(TouchPhase::Ended)), result);
        assert_eq!(pointer.wheel(end, &map, &event(TouchPhase::Ended)), None);
    }
    for phase in [
        TouchPhase::Started,
        TouchPhase::Moved,
        TouchPhase::Cancelled,
        TouchPhase::Ended,
    ] {
        assert_eq!(pointer.wheel(current, &map, &event(phase)), None);
    }
}

#[test]
fn a_single_pause_waits_for_the_deadline_and_never_follows_fullscreen_or_cancellation() {
    let mut player = Player::default();
    let a = target(&mut player);
    let b = target(&mut player);
    let mut keys = super::super::WindowKeys::default();
    let map = Keymap::default();
    let (d1, u1) = click(MouseButton::Left, 1);
    let (d2, u2) = click(MouseButton::Left, 2);
    let first = |p: &mut Pointer| {
        p.down(a, &map, &d1);
        assert_eq!(p.up(a, &map, &u1), None);
    };
    first(&mut keys.pointer);
    assert_eq!(keys.pointer.single(a, &map), Some(Command::TogglePause));
    assert_eq!(keys.pointer.single(a, &map), None);
    first(&mut keys.pointer);
    keys.pointer.down(a, &map, &d2);
    assert_eq!(keys.pointer.single(a, &map), None);
    assert_eq!(
        keys.pointer.up(a, &map, &u2),
        Some(Command::ToggleFullscreen)
    );
    assert_eq!(keys.pointer.single(a, &map), None);
    first(&mut keys.pointer);
    keys.clear();
    assert_eq!(keys.pointer.single(a, &map), None);
    first(&mut keys.pointer);
    assert_eq!(keys.pointer.single(b, &map), None);
    let mut immediate = Keymap::default();
    immediate
        .confirm(
            immediate
                .edit_gesture(Content::Video, Gesture::DoubleClick, None)
                .unwrap(),
        )
        .unwrap();
    keys.pointer.down(a, &immediate, &d1);
    assert_eq!(
        keys.pointer.up(a, &immediate, &u1),
        Some(Command::TogglePause)
    );
}

#[test]
fn default_ctrl_and_cmd_wheel_map_to_video_zoom_and_respect_host_and_content() {
    use iris_app::shortcuts::{Host, Scheme};

    let mut player = Player::default();
    let owner = player.open("clip.mp4".into()).unwrap().id();
    let video = Target {
        owner,
        content: Content::Video,
    };
    let audio = Target {
        owner,
        content: Content::Audio,
    };
    let mut pointer = Pointer::default();

    for host in [Host::Other, Host::Mac] {
        let map = Keymap::new(host, Scheme::Iris);
        let ctrl_up = ScrollEvent {
            delta: ScrollDelta::Lines(point(0., 1.)),
            modifiers: Modifiers {
                control: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let ctrl_down = ScrollEvent {
            delta: ScrollDelta::Lines(point(0., -1.)),
            ..ctrl_up.clone()
        };
        assert_eq!(pointer.wheel(video, &map, &ctrl_up), Some(Command::ZoomIn));
        assert_eq!(
            pointer.wheel(video, &map, &ctrl_down),
            Some(Command::ZoomOut)
        );
        // Audio has no default Ctrl/Cmd+wheel zoom binding.
        assert_eq!(pointer.wheel(audio, &map, &ctrl_up), None);

        let cmd_up = ScrollEvent {
            delta: ScrollDelta::Lines(point(0., 1.)),
            modifiers: Modifiers {
                platform: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let expected_cmd = (host == Host::Mac).then_some(Command::ZoomIn);
        assert_eq!(pointer.wheel(video, &map, &cmd_up), expected_cmd);

        // Both Ctrl and Cmd held together is ambiguous and ignored.
        let both = ScrollEvent {
            modifiers: Modifiers {
                control: true,
                platform: true,
                ..Default::default()
            },
            ..ctrl_up.clone()
        };
        assert_eq!(pointer.wheel(video, &map, &both), None);
    }

    // Clearing the default ControlWheel gesture disables video zoom wheel.
    let mut cleared = Keymap::default();
    cleared
        .confirm(
            cleared
                .edit_gesture(Content::Video, Gesture::ControlWheel, None)
                .unwrap(),
        )
        .unwrap();
    let ctrl_up = ScrollEvent {
        delta: ScrollDelta::Lines(point(0., 1.)),
        modifiers: Modifiers {
            control: true,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(pointer.wheel(video, &cleared, &ctrl_up), None);
}

#[test]
fn clearing_all_gestures_keeps_stage_right_click_menu_available_for_every_media_kind() {
    let mut map = Keymap::default();
    assert_eq!(
        stage_pointer_mode(&map, Content::Video),
        StagePointerMode::GesturesAndContextMenu
    );

    // Unbind every configurable gesture across Video, Audio, and Image.
    for content in [Content::Video, Content::Audio, Content::Image] {
        for &slot in Gesture::ALL {
            if map.gesture(content, slot).is_some() {
                map.confirm(map.edit_gesture(content, slot, None).unwrap())
                    .unwrap();
            }
        }
        assert_eq!(
            stage_pointer_mode(&map, content),
            StagePointerMode::ContextMenuOnly
        );
    }

    let (_, right_up) = click(MouseButton::Right, 1);
    assert!(opens_stage_menu(&right_up));
    let mut modified_right = right_up.clone();
    modified_right.modifiers.control = true;
    assert!(!opens_stage_menu(&modified_right));
    let (_, left_up) = click(MouseButton::Left, 1);
    assert!(!opens_stage_menu(&left_up));
}
