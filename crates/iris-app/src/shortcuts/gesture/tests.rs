use super::*;
use Content::*;
use Gesture::*;
use GestureAction::*;

#[test]
fn wheel_modifiers_use_the_keyboard_host_and_leave_the_os_launcher_alone() {
    for host in [Host::Mac, Host::Other] {
        assert_eq!(host.wheel_gesture(false, false, false), Some(Wheel));
        assert_eq!(host.wheel_gesture(true, false, false), Some(ControlWheel));
        assert_eq!(host.wheel_gesture(false, false, true), Some(ShiftWheel));
        assert_eq!(host.wheel_gesture(true, true, false), None);
        assert_eq!(host.wheel_gesture(true, false, true), None);
        assert_eq!(host.wheel_gesture(false, true, true), None);
    }
    assert_eq!(
        Host::Mac.wheel_gesture(false, true, false),
        Some(ControlWheel)
    );
    assert_eq!(Host::Other.wheel_gesture(false, true, false), None);
}

#[test]
fn private_and_reopened_windows_never_inherit_a_gesture_or_its_confirmation() {
    let mut normal = Keymap::default();
    let mut private = Keymap::default();
    let proposal = normal.edit_gesture(Video, Middle, Some(Mute)).unwrap();
    assert_eq!(private.confirm(proposal), Err(Error::Stale));
    let preview = normal.edit_gesture(Video, Middle, Some(Mute)).unwrap();
    normal.confirm(preview).unwrap();
    assert_eq!(private.gesture(Video, Middle), Some(Fullscreen));
    assert_eq!(normal.gesture(Audio, Middle), Some(Fullscreen));
    assert_eq!(normal.gesture(Video, Middle), Some(Mute));
    let pending = normal
        .edit_gesture(Video, Middle, Some(Fullscreen))
        .unwrap();
    drop(normal);
    let mut reopened = Keymap::default();
    assert_eq!(reopened.gesture(Video, Middle), Some(Fullscreen));
    assert_eq!(reopened.confirm(pending), Err(Error::Stale));
}

#[test]
fn independent_click_edits_and_local_reset_keep_keyboard_and_neighboring_edits() {
    let mut map = Keymap::default();
    let keyboard = map
        .edit(
            Command::TogglePause,
            Video,
            super::super::Edit::Replace("f8"),
        )
        .unwrap();
    map.confirm(keyboard).unwrap();
    for (scope, slot, action) in [
        (Video, Click, Pause),
        (Audio, Click, Pause),
        (Video, SideButtons, Seek),
    ] {
        map.confirm(map.edit_gesture(scope, slot, Some(action)).unwrap())
            .unwrap();
    }
    let replace = map.edit_gesture(Video, DoubleClick, Some(Mute)).unwrap();
    assert_eq!(map.gesture(Video, Click), Some(Pause));
    assert_eq!(replace.candidate().gesture(Video, Click), Some(Pause));
    assert_eq!(replace.candidate().gesture(Video, DoubleClick), Some(Mute));
    assert_eq!(
        replace
            .gesture_changes()
            .iter()
            .filter(|change| change.conflict)
            .count(),
        1
    );
    let obsolete = map.edit_gesture(Video, SideButtons, Some(Volume)).unwrap();
    map.confirm(replace).unwrap();
    assert_eq!(map.confirm(obsolete), Err(Error::Stale));
    map.confirm(map.edit_gesture(Video, DoubleClick, None).unwrap())
        .unwrap();
    assert_eq!(map.gesture(Video, DoubleClick), None);
    assert_eq!(map.gesture(Audio, Click), Some(Pause));
    assert_eq!(map.gesture(Video, SideButtons), Some(Seek));
    assert_eq!(map.recorded(Command::TogglePause, Video), ["f8"]);
}

#[test]
fn scope_projection_cannot_retarget_or_clear_a_different_content_type() {
    for scheme in super::super::Scheme::ALL {
        let mut map = Keymap::default();
        map.confirm(map.switch(scheme)).unwrap();
        for (scope, slot, action) in [
            (Video, Wheel, Speed),
            (Audio, Wheel, Volume),
            (Image, SideButtons, Media),
        ] {
            map.confirm(map.edit_gesture(scope, slot, Some(action)).unwrap())
                .unwrap();
        }
        let projection = map.export_for(Video).unwrap();
        assert_eq!(projection.gestures.len(), 7);
        assert!(matches!(
            map.import_for(Audio, projection.clone()),
            Err(Error::Scoped)
        ));
        map.confirm(map.edit_gesture(Video, Wheel, Some(Seek)).unwrap())
            .unwrap();
        let review = map.import_for(Video, projection).unwrap();
        assert_eq!(review.gesture_changes().len(), 1);
        assert!(review.gesture_changes()[0].conflict);
        map.confirm(review).unwrap();
        assert_eq!(map.gesture(Video, Wheel), Some(Speed));
        assert_eq!(map.gesture(Audio, Wheel), Some(Volume));
        assert_eq!(map.gesture(Image, SideButtons), Some(Media));
        let complete = map.export().unwrap();
        assert_eq!(complete.gestures.len(), 14);
        assert_eq!(
            map.import(complete.clone()).unwrap().candidate().export(),
            Ok(complete)
        );
    }
}

#[test]
fn import_cannot_replace_the_photo_pinch_drag_or_bind_incompatible_actions() {
    let map = Keymap::default();
    for (scope, slot, action) in [
        (Image, DoubleClick, Pause),
        (Image, Wheel, Volume),
        (Document, Middle, Palette),
        (Audio, SideButtons, Speed),
        (Video, ShiftWheel, Mute),
        (Idle, Click, Pause),
    ] {
        let mut data = Bindings::default();
        data.gestures.insert((scope, slot), action);
        assert!(map.import(data).is_err());
        assert!(map.edit_gesture(scope, slot, Some(action)).is_err());
    }
    let mut data = Bindings::default();
    data.gestures.insert((Video, Click), Pause);
    data.gestures.insert((Video, DoubleClick), Fullscreen);
    assert!(map.import(data).is_ok());
    assert_eq!(map.export(), Ok(Bindings::default()));
}

#[test]
fn every_editor_choice_maps_to_an_available_direction_without_escaping_its_scope() {
    for content in Content::ALL {
        for &gesture in Gesture::ALL {
            for &action in gesture.choices(content) {
                for forward in [false, true] {
                    let command = action.command(forward);
                    assert!(command.applies(content));
                    assert!(!command.awaits_extension());
                }
            }
        }
    }
    assert_eq!(Media.command(false), Command::OpenPrev);
    assert_eq!(Media.command(true), Command::OpenNext);
    assert_eq!(Seek.command(false), Command::SeekBack);
    assert_eq!(Volume.command(true), Command::VolumeUp);
    assert_eq!(Speed.command(false), Command::SpeedDown);
}

#[test]
fn fresh_video_defaults_coexist_and_replacing_double_click_does_not_delete_pause() {
    let mut map = Keymap::default();
    for (gesture, action) in [
        (Click, Pause),
        (DoubleClick, Fullscreen),
        (Wheel, Volume),
        (ShiftWheel, Seek),
        (Middle, Fullscreen),
        (SideButtons, Media),
    ] {
        assert_eq!(map.gesture(Video, gesture), Some(action));
    }
    map.confirm(map.edit_gesture(Video, DoubleClick, Some(Mute)).unwrap())
        .unwrap();
    assert_eq!(map.gesture(Video, Click), Some(Pause));
    let saved = map.export().unwrap();
    let mut reopened = Keymap::default();
    reopened.confirm(reopened.import(saved).unwrap()).unwrap();
    assert_eq!(reopened.gesture(Video, Click), Some(Pause));
    assert_eq!(reopened.gesture(Video, DoubleClick), Some(Mute));
}
