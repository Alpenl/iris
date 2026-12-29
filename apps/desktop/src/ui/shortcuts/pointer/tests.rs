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
