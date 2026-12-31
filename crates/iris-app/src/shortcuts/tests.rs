use super::*;
use Command::*;
use Content::*;

fn route(map: &Keymap, content: Content, key: &str) -> Route {
    map.resolve(content, Focus::Content, &Chord::parse(key).unwrap())
}

fn set(map: &mut Keymap, cmd: Command, content: Content, key: &str) {
    let preview = map.edit(cmd, content, Edit::Replace(key)).unwrap();
    map.confirm(preview).unwrap();
}

#[test]
fn frozen_families_keep_their_distinct_keys_but_navigation_is_always_reachable() {
    assert_eq!(Command::ALL.len(), 100);
    for host in [Host::Mac, Host::Other] {
        for (scheme, directory, info, aspect, volume, frame, next) in [
            (Scheme::Iris, "tab", "i", "c", "up", ".", "pagedown"),
            (Scheme::Mpv, "tab", "i", "shift-a", "0", ".", "shift-."),
            (Scheme::PotPlayer, "f7", "tab", "f6", "up", "f", "pagedown"),
            (Scheme::Iina, "tab", "i", "c", "up", ".", "secondary-right"),
        ] {
            let map = Keymap::new(host, scheme);
            assert_eq!(ToggleDirectory.default_key(scheme), directory);
            assert_eq!(ToggleInfo.default_key(scheme), info);
            assert_eq!(CycleAspect.default_key(scheme), aspect);
            assert_eq!(route(&map, Video, volume), Route::Command(VolumeUp));
            assert_eq!(route(&map, Video, frame), Route::Command(FrameForward));
            assert_eq!(route(&map, Audio, next), Route::Command(OpenNext));
            assert_eq!(route(&map, Image, "space"), Route::Command(PhotoAdvance));
            assert_eq!(route(&map, Video, "space"), Route::Command(TogglePause));
            assert_eq!(route(&map, Audio, "space"), Route::Command(TogglePause));
            assert_eq!(route(&map, Video, "tab"), Route::Host(HostKey::NextFocus));
            assert_eq!(
                route(&map, Audio, "shift-tab"),
                Route::Host(HostKey::PreviousFocus)
            );
            assert_eq!(route(&map, Video, "f6"), Route::Host(HostKey::NextRegion));
            assert_eq!(
                route(&map, Video, "shift-f6"),
                Route::Host(HostKey::PreviousRegion)
            );
            let retired = if scheme == Scheme::PotPlayer {
                ToggleInfo
            } else {
                ToggleDirectory
            };
            assert!(
                map.conflicts()
                    .iter()
                    .any(|conflict| conflict.command == retired
                        && conflict.content == Video
                        && conflict.key == "tab")
            );
            assert_eq!(
                map.conflicts()
                    .iter()
                    .any(|conflict| conflict.command == CycleAspect && conflict.key == "f6"),
                scheme == Scheme::PotPlayer
            );
            assert!(
                map.conflicts()
                    .iter()
                    .all(|conflict| matches!(conflict.with, Blocker::Host(_)))
            );
            assert_eq!(
                route(&map, Video, "secondary-shift-p"),
                Route::Command(OpenPalette)
            );
            assert_eq!(
                route(&map, Video, "secondary-i"),
                Route::Command(ToggleInfo)
            );
        }
    }
    assert!(ToggleDirectory.matches("目录"));
    assert!(ToggleInfo.matches("信息"));
    assert!(CycleAspect.matches("aspect RATIO"));
    for &cmd in Command::ALL {
        assert_eq!(Command::from_id(cmd.id()), Some(cmd));
        assert!(cmd.matches(cmd.zh()) && cmd.matches(cmd.en()));
    }
}

#[test]
fn video_edits_preview_without_stealing_photo_or_audio_bindings_and_reset_only_one_row() {
    let mut map = Keymap::default();
    let change = map.edit(TogglePause, Video, Edit::Replace("up")).unwrap();
    assert_eq!(route(&map, Video, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "up"), Route::Command(VolumeUp));
    assert!(
        change
            .conflicts()
            .iter()
            .any(|conflict| conflict.content == Video
                && conflict.command == VolumeUp
                && conflict.with == Blocker::Command(TogglePause))
    );
    map.confirm(change).unwrap();
    assert_eq!(route(&map, Video, "space"), Route::Unbound);
    assert_eq!(route(&map, Video, "up"), Route::Command(TogglePause));
    assert_eq!(route(&map, Audio, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Image, "space"), Route::Command(PhotoAdvance));
    assert_eq!(route(&map, Audio, "up"), Route::Command(VolumeUp));
    set(&mut map, ToggleMute, Audio, "f8");
    let reset = map.edit(TogglePause, Video, Edit::Reset).unwrap();
    map.confirm(reset).unwrap();
    assert_eq!(route(&map, Video, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "up"), Route::Command(VolumeUp));
    assert_eq!(route(&map, Audio, "f8"), Route::Command(ToggleMute));
}

#[test]
fn same_file_same_values_and_other_windows_cannot_revive_a_stale_preview() {
    let mut first = Keymap::default();
    let mut other = Keymap::default();
    let wrong = first.edit(VolumeUp, Video, Edit::Replace("m")).unwrap();
    assert_eq!(other.confirm(wrong), Err(Error::Stale));
    let old = first.edit(VolumeUp, Video, Edit::Replace("m")).unwrap();
    set(&mut first, ToggleMute, Video, "f9");
    set(&mut first, ToggleMute, Video, "m");
    assert_eq!(first.confirm(old), Err(Error::Stale));
    assert_eq!(route(&first, Video, "m"), Route::Command(ToggleMute));
}

#[test]
fn legacy_import_retains_reserved_and_unavailable_keys_and_suppresses_ambiguous_owners() {
    let mut data = Bindings {
        scheme: Scheme::PotPlayer,
        ..Bindings::default()
    };
    for (id, key) in [
        ("toggle_pause", "tab"),
        ("volume_up", "f8"),
        ("volume_down", "F8"),
        ("plugin:gone:jump", "f9"),
        ("open_future", "ctrl-u"),
        ("toggle_mute", ""),
    ] {
        data.overrides.insert(id.into(), key.into());
    }
    data.extra_bindings
        .insert("toggle_pause".into(), vec!["f6".into(), "f10".into()]);
    let mut map = Keymap::default();
    let preview = map.import(data.clone()).unwrap();
    assert_eq!(map.scheme(), Scheme::Iris);
    assert!(
        preview
            .conflicts()
            .iter()
            .any(|c| c.command == TogglePause && c.key == "f6")
    );
    map.confirm(preview).unwrap();
    assert_eq!(map.scheme(), Scheme::PotPlayer);
    assert_eq!(map.export().unwrap(), data);
    assert_eq!(route(&map, Video, "tab"), Route::Host(HostKey::NextFocus));
    assert_eq!(route(&map, Video, "f8"), Route::Blocked);
    assert_eq!(route(&map, Video, "f10"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "m"), Route::Unbound);
    assert_eq!(route(&map, Video, "f9"), Route::Unbound);
    set(&mut map, VolumeDown, Video, "f8");
    assert_eq!(route(&map, Video, "f8"), Route::Command(VolumeDown));
    assert_eq!(route(&map, Audio, "f8"), Route::Blocked);
    assert_eq!(map.export(), Err(Error::Scoped));
}

#[test]
fn shortcut_resolution_leaves_composition_editing_and_local_navigation_alone() {
    let map = Keymap::default();
    for focus in [Focus::Text, Focus::Composing, Focus::Modal] {
        for key in [
            "space",
            "a",
            "m",
            "]",
            "right",
            "alt-x",
            "secondary-c",
            "ctrl-shift-l",
        ] {
            assert_eq!(
                map.resolve(Video, focus, &Chord::parse(key).unwrap()),
                Route::Local
            );
        }
    }
    for (focus, key) in [
        (Focus::Button, "space"),
        (Focus::Button, "enter"),
        (Focus::Timeline, "end"),
        (Focus::Timeline, "right"),
        (Focus::Volume, "left"),
        (Focus::InputList, "right"),
        (Focus::Composing, "tab"),
        (Focus::Composing, "escape"),
    ] {
        assert_eq!(
            map.resolve(Video, focus, &Chord::parse(key).unwrap()),
            Route::Local
        );
    }
    assert_eq!(route(&map, Video, "{"), Route::Command(PrevChapter));
    assert_eq!(route(&map, Video, "shift-]"), Route::Command(NextChapter));
    assert_eq!(
        route(&map, Video, "ctrl-shift-l"),
        Route::Command(CycleAbLoop)
    );
    assert_eq!(
        route(&map, Video, "ctrl-shift-alt-l"),
        Route::Command(ClearAbLoop)
    );
    assert_eq!(route(&map, Image, "+"), Route::Command(ZoomIn));
}

#[test]
fn primary_modifiers_and_shifted_punctuation_normalize_for_the_actual_host() {
    for host in [Host::Mac, Host::Other] {
        let map = Keymap::new(host, Scheme::Iina);
        let primary = if host == Host::Mac {
            "command"
        } else {
            "control"
        };
        assert_eq!(
            route(&map, Audio, &format!("{primary}-ArrowRight")),
            Route::Command(OpenNext)
        );
        assert_eq!(
            route(&map, Video, &format!("{primary}-Shift-p")),
            Route::Command(OpenPalette)
        );
        assert_eq!(
            route(&map, Video, &format!("{primary}-alt-shift-r")),
            Route::Host(HostKey::ResetAppearance)
        );
        assert_eq!(Chord::parse("ctrl-?"), Chord::parse("control-shift-/"));
        assert_eq!(
            Chord::from_parts("{", false, false, false, false),
            Chord::parse("shift-[")
        );
        assert_eq!(
            Chord::from_parts(" ", false, false, false, false),
            Chord::parse("space")
        );
        assert_eq!(
            route(&map, Video, "ctrl-shift-l"),
            Route::Command(CycleAbLoop)
        );
        assert_eq!(
            route(&map, Image, &format!("{primary}-w")),
            Route::Host(HostKey::CloseWindow)
        );
        // Both physical close chords are intercepted before keymap dispatch.
        let alternate = if host == Host::Mac { "control" } else { "cmd" };
        for key in ["w", "q"] {
            assert!(matches!(
                map.edit(OpenFile, Idle, Edit::Replace(&format!("{alternate}-{key}"))),
                Err(Error::Protected(HostKey::System))
            ));
        }
        assert_eq!(
            map.keys(OpenFile, Idle),
            [if host == Host::Mac { "⌘O" } else { "Ctrl+O" }]
        );
        assert_eq!(map.keys(OpenFile, Video), map.keys(OpenFile, Idle));
        assert_eq!(map.keys(PhotoAdvance, Video), Vec::<String>::new());
    }
    let mpv = Keymap::new(Host::Other, Scheme::Mpv);
    assert_eq!(route(&mpv, Audio, "ctrl--"), Route::Command(AudioDelayBack));
    assert_eq!(
        route(&mpv, Audio, "ctrl-shift-0"),
        Route::Command(AudioDelayReset)
    );
    assert_eq!(route(&mpv, Video, ">"), Route::Command(OpenNext));
    assert_eq!(route(&mpv, Image, "1"), Route::Command(ToggleImageSize));
    assert_eq!(route(&mpv, Image, "ctrl-1"), Route::Command(RatePhoto1));
    assert_eq!(route(&mpv, Audio, "pageup"), Route::Command(PrevChapter));
    assert_eq!(route(&mpv, Video, "up"), Route::Command(SeekForwardLarge));
    assert_eq!(route(&mpv, Video, "0"), Route::Command(VolumeUp));
}

#[test]
fn malformed_records_and_extra_bindings_cannot_partially_install() {
    let map = Keymap::default();
    for raw in [
        "",
        "alt-",
        "ctrl-\n",
        "control-control",
        "abc-def",
        "shift-ctrl",
        "\u{2066}m",
        "platform",
        "shift-fn",
        "a b",
    ] {
        assert!(Chord::parse(raw).is_err(), "{raw:?}");
    }
    let mut data = Bindings::default();
    data.extra_bindings.insert(
        "toggle_pause".into(),
        vec!["f1".into(), "f2".into(), "f3".into(), "f4".into()],
    );
    assert!(matches!(map.import(data), Err(Error::TooMany)));
    for reserved in [
        "tab",
        "shift-tab",
        "f6",
        "shift-f6",
        "secondary-shift-p",
        "secondary-w",
        "secondary-q",
        "escape",
    ] {
        assert!(matches!(
            map.edit(ToggleMute, Video, Edit::Replace(reserved)),
            Err(Error::Protected(_))
        ));
    }
    assert!(matches!(
        map.edit(PhotoAdvance, Video, Edit::Disable),
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        map.edit(CycleAspect, Video, Edit::Replace("ctrl-alt-j")),
        Err(Error::Unavailable)
    ));
    assert_eq!(route(&map, Image, "c"), Route::Blocked);
    assert_eq!(route(&map, Video, "c"), Route::Command(CycleAspect));
    assert_eq!(map.export(), Ok(Bindings::default()));
}

#[test]
fn overlapping_claims_choose_the_narrower_custom_scope_and_preserve_neighboring_contexts() {
    let mut profile = Bindings::default();
    profile.overrides.insert("toggle_pause".into(), "f8".into());
    profile
        .overrides
        .insert("frame_forward".into(), "f8".into());
    profile
        .extra_bindings
        .insert("frame_forward".into(), vec!["f9".into()]);
    let mut map = Keymap::default();
    map.confirm(map.import(profile).unwrap()).unwrap();
    assert_eq!(route(&map, Video, "f8"), Route::Command(FrameForward));
    assert_eq!(route(&map, Audio, "f8"), Route::Command(TogglePause));
    assert_eq!(route(&map, Document, "f8"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "f9"), Route::Command(FrameForward));
    assert!(map.conflicts().iter().any(|c| c.command == TogglePause
        && c.content == Video
        && c.with == Blocker::Command(FrameForward)));
    map.confirm(map.edit(FrameForward, Video, Edit::Reset).unwrap())
        .unwrap();
    assert_eq!(route(&map, Video, "f8"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "."), Route::Command(FrameForward));
    assert_eq!(route(&map, Video, "f9"), Route::Unbound);
    map.confirm(map.switch(Scheme::PotPlayer)).unwrap();
    assert_eq!(route(&map, Video, "f"), Route::Command(FrameForward));
    assert_eq!(route(&map, Video, "f8"), Route::Command(TogglePause));
}

#[test]
fn extras_are_bounded_and_disabled_rows_do_not_resurface_on_a_scheme_change() {
    let mut map = Keymap::default();
    for spec in ["f8", "f9", "f10"] {
        map.confirm(map.edit(FrameForward, Video, Edit::Add(spec)).unwrap())
            .unwrap();
    }
    assert!(matches!(
        map.edit(FrameForward, Video, Edit::Add("f11")),
        Err(Error::TooMany)
    ));
    map.confirm(map.edit(FrameForward, Video, Edit::Remove("f9")).unwrap())
        .unwrap();
    assert_eq!(route(&map, Video, "f9"), Route::Unbound);
    assert_eq!(route(&map, Video, "f8"), Route::Command(FrameForward));
    let saved = map.export().unwrap();
    assert_eq!(saved.extra_bindings["frame_forward"], ["f8", "f10"]);
    map.confirm(map.edit(FrameForward, Video, Edit::Disable).unwrap())
        .unwrap();
    map.confirm(map.switch(Scheme::PotPlayer)).unwrap();
    assert_eq!(route(&map, Video, "f"), Route::Unbound);
    map.confirm(map.edit(FrameForward, Video, Edit::Reset).unwrap())
        .unwrap();
    assert_eq!(route(&map, Video, "f"), Route::Command(FrameForward));
    assert_eq!(map.export().unwrap().scheme, Scheme::PotPlayer);
}

#[test]
fn exporting_a_scoped_edit_never_changes_an_unrelated_window_or_content() {
    let mut map = Keymap::default();
    set(&mut map, TogglePause, Video, "f10");
    assert_eq!(map.export(), Err(Error::Scoped));
    assert_eq!(map.export_for(Audio), Keymap::default().export_for(Audio));
    let video = map.export_for(Video).unwrap();
    assert_eq!(video.overrides["toggle_pause"], "f10");
    assert_eq!(route(&map, Video, "f10"), Route::Command(TogglePause));
    assert_eq!(route(&map, Audio, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Document, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Image, "space"), Route::Command(PhotoAdvance));
}

#[test]
fn scoped_roundtrip_retains_a_user_disabled_opt_in_gesture() {
    let mut map = Keymap::default();
    map.confirm(map.edit(HoldSpeedBoost, Video, Edit::Disable).unwrap())
        .unwrap();
    assert_eq!(map.export(), Err(Error::Scoped));
    let projection = map.export_for(Video).unwrap();
    assert_eq!(
        projection
            .overrides
            .get("hold_speed_boost")
            .map(String::as_str),
        Some("")
    );
    let mut restored = Keymap::default();
    restored
        .confirm(restored.import_for(Video, projection).unwrap())
        .unwrap();
    assert!(restored.customized(HoldSpeedBoost, Video));
    assert!(!restored.customized(HoldSpeedBoost, Audio));
    assert!(matches!(
        restored.import_for(
            Audio,
            Bindings {
                scheme: Scheme::Iina,
                ..Bindings::default()
            }
        ),
        Err(Error::Scoped)
    ));
}

#[test]
fn switching_schemes_never_grows_a_four_key_row_past_the_import_limit() {
    let mut original = Bindings {
        scheme: Scheme::Mpv,
        ..Bindings::default()
    };
    original.extra_bindings.insert(
        "ui_size_up".into(),
        ["f1", "f2", "f3", "f4"].map(String::from).to_vec(),
    );
    let mut map = Keymap::default();
    map.confirm(map.import(original).unwrap()).unwrap();
    map.confirm(map.switch(Scheme::Iris)).unwrap();
    assert_eq!(map.recorded(UiSizeUp, Idle), ["f1", "f2", "f3", "f4"]);
    assert!(map.import(map.export().unwrap()).is_ok());
}

#[test]
fn explicit_content_import_cannot_replace_unknown_targets_or_neighboring_edits() {
    let mut imported = Keymap::default().export_for(Video).unwrap();
    imported
        .overrides
        .insert("toggle_pause".into(), "f8".into());
    imported
        .extra_bindings
        .insert("toggle_pause".into(), vec!["f10".into()]);
    let mut map = Keymap::default();
    set(&mut map, PhotoAdvance, Image, "f9");
    map.confirm(map.import_for(Video, imported.clone()).unwrap())
        .unwrap();
    assert_eq!(route(&map, Video, "f8"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "f10"), Route::Command(TogglePause));
    assert_eq!(route(&map, Image, "f9"), Route::Command(PhotoAdvance));
    assert_eq!(route(&map, Audio, "space"), Route::Command(TogglePause));
    imported
        .overrides
        .insert("plugin:sample:action".into(), "f7".into());
    assert!(matches!(
        map.import_for(Video, imported),
        Err(Error::Scoped)
    ));
    assert_eq!(route(&map, Video, "f10"), Route::Command(TogglePause));
}

#[test]
fn an_extra_does_not_promote_the_current_default_to_a_permanent_primary() {
    let mut map = Keymap::default();
    map.confirm(map.edit(FrameForward, Video, Edit::Add("f8")).unwrap())
        .unwrap();
    let saved = map.export().unwrap();
    assert!(!saved.overrides.contains_key("frame_forward"));
    assert_eq!(saved.extra_bindings["frame_forward"], ["f8"]);
    map.confirm(map.switch(Scheme::PotPlayer)).unwrap();
    assert_eq!(map.recorded(FrameForward, Video), ["f", "f8"]);
    assert_eq!(route(&map, Video, "."), Route::Command(SubDelayForward));
    map.confirm(map.edit(FrameForward, Video, Edit::Remove("f8")).unwrap())
        .unwrap();
    assert_eq!(map.recorded(FrameForward, Video), ["f"]);
    assert!(!map.customized(FrameForward, Video));
}

#[test]
fn reset_all_clears_keyboard_customizations_and_keeps_scheme_and_gestures() {
    let mut map = Keymap::new(Host::CURRENT, Scheme::PotPlayer);
    assert!(!map.reset_all());

    let stale = map.edit(ToggleMute, Video, Edit::Replace("f8")).unwrap();
    set(&mut map, TogglePause, Video, "f9");
    map.confirm(map.edit(FrameForward, Video, Edit::Add("f10")).unwrap())
        .unwrap();
    map.confirm(
        map.edit_gesture(Video, Gesture::Middle, Some(GestureAction::Mute))
            .unwrap(),
    )
    .unwrap();
    assert!(map.customized(TogglePause, Video));
    assert!(map.customized(FrameForward, Video));

    let pending_after_edits = map.edit(ToggleMute, Audio, Edit::Replace("f11")).unwrap();
    assert!(map.reset_all());
    assert!(!map.reset_all());
    assert_eq!(map.confirm(stale), Err(Error::Stale));
    assert_eq!(map.confirm(pending_after_edits), Err(Error::Stale));
    assert_eq!(map.scheme(), Scheme::PotPlayer);
    assert!(!map.customized(TogglePause, Video));
    assert!(!map.customized(FrameForward, Video));
    assert_eq!(route(&map, Video, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "f"), Route::Command(FrameForward));
    assert_eq!(route(&map, Video, "f9"), Route::Unbound);
    assert_eq!(route(&map, Video, "f10"), Route::Unbound);
    assert_eq!(
        map.gesture(Video, Gesture::Middle),
        Some(GestureAction::Mute)
    );
}
