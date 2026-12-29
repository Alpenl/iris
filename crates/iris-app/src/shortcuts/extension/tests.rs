use super::*;
use crate::shortcuts::{Edit, Host, Scheme};
const PHOTO: Command = Command::PhotoCompare;
const IMAGE: Content = Content::Image;

fn imported(key: &str) -> Keymap {
    let mut map = Keymap::new(Host::Other, Scheme::Iris);
    let mut legacy = Bindings::default();
    legacy.overrides.insert(PHOTO.id().into(), key.into());
    legacy
        .overrides
        .insert("next_highlight".into(), "shift-x".into());
    legacy.overrides.insert("open_palette".into(), "tab".into());
    let review = map.import_extension(PHOTO, &legacy).unwrap();
    map.confirm(review).unwrap();
    map
}

#[test]
fn import_one_command_and_restore_after_an_independent_offline_install() {
    let map = imported("alt-shift-c");
    let key = Chord::parse("alt-shift-c").unwrap();
    let owner = 3;
    let mut bindings = ExtensionBindings::default();
    assert_eq!(map.recorded(PHOTO, IMAGE), ["alt-shift-c"]);
    assert_eq!(
        map.recorded(Command::NextHighlight, Content::Video),
        ["ctrl-alt-j"]
    );
    assert_eq!(map.resolve(IMAGE, Focus::Content, &key), Route::Blocked);
    assert_eq!(
        bindings.status(&map, PHOTO, IMAGE, Availability::Missing),
        Status::Missing
    );
    bindings.decline(PHOTO);
    for _ in 0..2 {
        assert_eq!(
            bindings.status(&map, PHOTO, IMAGE, Availability::Missing),
            Status::Declined
        );
    }
    assert_eq!(
        bindings.status(&map, PHOTO, IMAGE, Availability::Disabled),
        Status::Disabled
    );
    assert_eq!(
        bindings.status(&map, PHOTO, IMAGE, Availability::Locked),
        Status::Locked
    );
    assert_eq!(
        bindings.status(&map, PHOTO, IMAGE, Availability::Ready(&owner)),
        Status::AwaitingConfirmation
    );
    let review = bindings.review(&map, PHOTO, IMAGE, &owner).unwrap();
    assert_eq!(
        bindings.resolve(&map, IMAGE, Focus::Content, &key, &owner),
        None
    );
    bindings.confirm(&map, review, &owner).unwrap();
    assert_eq!(
        bindings.resolve(&map, IMAGE, Focus::Content, &key, &owner),
        Some(PHOTO)
    );
    for focus in [
        Focus::Text,
        Focus::Composing,
        Focus::Modal,
        Focus::Workspace,
    ] {
        assert_eq!(bindings.resolve(&map, IMAGE, focus, &key, &owner), None);
    }
    assert_eq!(
        bindings.resolve(&map, Content::Video, Focus::Content, &key, &owner),
        None
    );
    assert_eq!(
        bindings.resolve(&map, IMAGE, Focus::Content, &key, &9),
        None
    );
    bindings.revoke(&owner);
    assert_eq!(
        bindings.resolve(&map, IMAGE, Focus::Content, &key, &owner),
        None
    );
    assert_eq!(map.recorded(PHOTO, IMAGE), ["alt-shift-c"]);
}

#[test]
fn blocked_keys_explicit_unbinding_and_stale_reviews_cannot_be_activated() {
    let mut state = ExtensionBindings::default();
    for key in ["f6", "tab", "="] {
        let map = imported(key);
        assert_eq!(
            state.status(&map, PHOTO, IMAGE, Availability::Ready(&7)),
            Status::Conflict
        );
        assert!(state.review(&map, PHOTO, IMAGE, &7).is_err());
    }
    let mut map = imported("");
    assert_eq!(
        state.status(&map, PHOTO, IMAGE, Availability::Ready(&7)),
        Status::Unbound
    );
    assert!(
        map.import_extension(Command::OpenPalette, &Bindings::default())
            .is_err()
    );
    map = imported("shift-alt-c");
    let review = state.review(&map, PHOTO, IMAGE, &7).unwrap();
    state.revoke(&7);
    assert_eq!(state.confirm(&map, review, &7), Err(Error::Stale));
    let review = state.review(&map, PHOTO, IMAGE, &7).unwrap();
    assert_eq!(state.confirm(&map, review, &8), Err(Error::Stale));
    let review = state.review(&map, PHOTO, IMAGE, &7).unwrap();
    assert!(
        map.edit(Command::ZoomIn, IMAGE, Edit::Replace("alt-shift-c"))
            .is_err()
    );
    let mut new_profile = map.export().unwrap();
    new_profile
        .overrides
        .insert(Command::ZoomIn.id().into(), "alt-shift-c".into());
    map.confirm(map.import(new_profile).unwrap()).unwrap();
    assert_eq!(state.confirm(&map, review, &7), Err(Error::Stale));
    assert_eq!(
        state.status(&map, PHOTO, IMAGE, Availability::Ready(&7)),
        Status::Conflict
    );
}

#[test]
fn restoring_playback_does_not_restore_image_or_another_playback_scope() {
    let mut map = Keymap::new(Host::Other, Scheme::Iris);
    let mut original = Bindings::default();
    original
        .extra_bindings
        .insert("next_highlight".into(), vec!["alt-shift-k".into()]);
    let cmd = Command::NextHighlight;
    map.confirm(map.import_extension(cmd, &original).unwrap())
        .unwrap();
    let mut state = ExtensionBindings::default();
    state.decline(PHOTO);
    let owner = 4;
    let video = Content::Video;
    let review = state.review(&map, cmd, video, &owner).unwrap();
    state.confirm(&map, review, &owner).unwrap();
    for key in ["ctrl-alt-j", "alt-shift-k"] {
        let key = Chord::parse(key).unwrap();
        assert_eq!(
            state.resolve(&map, video, Focus::Content, &key, &owner),
            Some(cmd)
        );
        assert_eq!(
            state.resolve(&map, Content::Audio, Focus::Content, &key, &owner),
            None
        );
        assert_eq!(
            state.resolve(&map, IMAGE, Focus::Content, &key, &owner),
            None
        );
    }
    assert_eq!(state.declined().collect::<Vec<_>>(), [PHOTO]);
    state.revoke(&owner);
    assert_eq!(
        state.status(&map, cmd, video, Availability::Ready(&owner)),
        Status::AwaitingConfirmation
    );
}
