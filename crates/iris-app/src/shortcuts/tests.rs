use super::*;
use Command::*;
use Content::*;

fn route(map: &Keymap, content: Content, key: &str) -> Route {
    map.resolve(content, Focus::Content, &Chord::parse(key).unwrap())
}

fn edit_ok(map: &mut Keymap, cmd: Command, content: Content, edit: Edit<'_>) {
    let preview = map.edit(cmd, content, edit).unwrap();
    map.confirm(preview).unwrap();
}

fn set(map: &mut Keymap, cmd: Command, content: Content, key: &str) {
    edit_ok(map, cmd, content, Edit::Replace(key));
}

#[test]
fn frozen_families_keep_their_distinct_keys_but_navigation_is_always_reachable() {
    assert_eq!(Command::ALL.len(), 103);
    for host in [Host::Mac, Host::Other] {
        for (scheme, directory, info, aspect, volume, frame, next) in [
            (Scheme::Iris, "tab", "i", "c", "up", ".", "pagedown"),
            (Scheme::Mpv, "tab", "i", "shift-a", "0", ".", "shift-."),
            (Scheme::PotPlayer, "f7", "tab", "f6", "up", "f", "pagedown"),
            (Scheme::Iina, "tab", "i", "c", "up", ".", "secondary-right"),
        ] {
            let map = Keymap::new(host, scheme);
            assert_eq!(
                (
                    ToggleDirectory.default_key(scheme),
                    ToggleInfo.default_key(scheme),
                    CycleAspect.default_key(scheme)
                ),
                (directory, info, aspect)
            );
            for (c, k, want) in [
                (Video, volume, Route::Command(VolumeUp)),
                (Video, frame, Route::Command(FrameForward)),
                (Audio, next, Route::Command(OpenNext)),
                (Image, "space", Route::Command(PhotoAdvance)),
                (Video, "space", Route::Command(TogglePause)),
                (Audio, "space", Route::Command(TogglePause)),
                (Video, "tab", Route::Host(HostKey::NextFocus)),
                (Audio, "shift-tab", Route::Host(HostKey::PreviousFocus)),
                (Video, "f6", Route::Host(HostKey::NextRegion)),
                (Video, "shift-f6", Route::Host(HostKey::PreviousRegion)),
                (Video, "secondary-shift-p", Route::Command(OpenPalette)),
                (Video, "secondary-i", Route::Command(ToggleInfo)),
            ] {
                assert_eq!(route(&map, c, k), want);
            }
            let retired = if scheme == Scheme::PotPlayer {
                ToggleInfo
            } else {
                ToggleDirectory
            };
            assert!(
                map.conflicts()
                    .iter()
                    .any(|c| c.command == retired && c.content == Video && c.key == "tab")
            );
            assert_eq!(
                map.conflicts()
                    .iter()
                    .any(|c| c.command == CycleAspect && c.key == "f6"),
                scheme == Scheme::PotPlayer
            );
            assert!(
                map.conflicts()
                    .iter()
                    .all(|c| matches!(c.with, Blocker::Host(_)))
            );
        }
    }
    assert!(
        ToggleDirectory.matches("目录")
            && ToggleInfo.matches("信息")
            && CycleAspect.matches("aspect RATIO")
            && PhotoKeepView.matches("\u{212A}eep")
    );
    for &cmd in Command::ALL {
        assert_eq!(Command::from_id(cmd.id()), Some(cmd));
        assert!(cmd.matches(cmd.zh()) && cmd.matches(cmd.en()));
    }
}

#[test]
fn video_edits_preview_without_stealing_photo_or_audio_bindings_and_reset_only_one_row() {
    let mut map = Keymap::default();
    let change = map.edit(TogglePause, Video, Edit::Replace("up")).unwrap();
    assert_eq!(
        (route(&map, Video, "space"), route(&map, Video, "up")),
        (Route::Command(TogglePause), Route::Command(VolumeUp))
    );
    assert!(change.conflicts().iter().any(|c| c.content == Video
        && c.command == VolumeUp
        && c.with == Blocker::Command(TogglePause)));
    map.confirm(change).unwrap();
    for (c, k, want) in [
        (Video, "space", Route::Unbound),
        (Video, "up", Route::Command(TogglePause)),
        (Audio, "space", Route::Command(TogglePause)),
        (Image, "space", Route::Command(PhotoAdvance)),
        (Audio, "up", Route::Command(VolumeUp)),
    ] {
        assert_eq!(route(&map, c, k), want);
    }
    set(&mut map, ToggleMute, Audio, "f8");
    edit_ok(&mut map, TogglePause, Video, Edit::Reset);
    assert_eq!(route(&map, Video, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "up"), Route::Command(VolumeUp));
    assert_eq!(route(&map, Audio, "f8"), Route::Command(ToggleMute));
}

#[test]
fn same_file_same_values_and_other_windows_cannot_revive_a_stale_preview() {
    let (mut first, mut other) = (Keymap::default(), Keymap::default());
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
    assert_eq!(
        (map.scheme(), map.export().unwrap()),
        (Scheme::PotPlayer, data)
    );
    for (k, want) in [
        ("tab", Route::Host(HostKey::NextFocus)),
        ("f8", Route::Blocked),
        ("f10", Route::Command(TogglePause)),
        ("m", Route::Unbound),
        ("f9", Route::Unbound),
    ] {
        assert_eq!(route(&map, Video, k), want);
    }
    set(&mut map, VolumeDown, Video, "f8");
    assert_eq!(
        (route(&map, Video, "f8"), route(&map, Audio, "f8")),
        (Route::Command(VolumeDown), Route::Blocked)
    );
    assert_eq!(map.export(), Err(Error::Scoped));
}

#[test]
fn shortcut_resolution_leaves_composition_editing_and_local_navigation_alone() {
    let map = Keymap::default();
    for focus in [Focus::Text, Focus::Composing, Focus::Modal] {
        for key in "space|a|m|]|right|alt-x|secondary-c|ctrl-shift-l".split('|') {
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
    for (c, k, want) in [
        (Video, "{", Route::Command(PrevChapter)),
        (Video, "shift-]", Route::Command(NextChapter)),
        (Video, "ctrl-shift-l", Route::Command(CycleAbLoop)),
        (Video, "ctrl-shift-alt-l", Route::Command(ClearAbLoop)),
        (Image, "+", Route::Command(ZoomIn)),
    ] {
        assert_eq!(route(&map, c, k), want);
    }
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
        for (c, k, want) in [
            (
                Audio,
                format!("{primary}-ArrowRight"),
                Route::Command(OpenNext),
            ),
            (
                Video,
                format!("{primary}-Shift-p"),
                Route::Command(OpenPalette),
            ),
            (
                Video,
                format!("{primary}-alt-shift-r"),
                Route::Host(HostKey::ResetAppearance),
            ),
            (Video, "ctrl-shift-l".into(), Route::Command(CycleAbLoop)),
            (
                Image,
                format!("{primary}-w"),
                Route::Host(HostKey::CloseWindow),
            ),
        ] {
            assert_eq!(route(&map, c, &k), want);
        }
        assert_eq!(Chord::parse("ctrl-?"), Chord::parse("control-shift-/"));
        assert_eq!(
            Chord::from_parts("{", false, false, false, false),
            Chord::parse("shift-[")
        );
        assert_eq!(
            Chord::from_parts(" ", false, false, false, false),
            Chord::parse("space")
        );
        let alternate = if host == Host::Mac { "control" } else { "cmd" };
        for key in ["w", "q"] {
            assert_eq!(
                map.edit(OpenFile, Idle, Edit::Replace(&format!("{alternate}-{key}")))
                    .err(),
                Some(Error::Protected(HostKey::System))
            );
        }
        assert_eq!(
            map.keys(OpenFile, Idle),
            [if host == Host::Mac { "⌘O" } else { "Ctrl+O" }]
        );
        assert_eq!(map.keys(OpenFile, Video), map.keys(OpenFile, Idle));
        assert_eq!(map.keys(PhotoAdvance, Video), Vec::<String>::new());
    }
    let mpv = Keymap::new(Host::Other, Scheme::Mpv);
    for (c, k, want) in [
        (Audio, "ctrl--", AudioDelayBack),
        (Audio, "ctrl-shift-0", AudioDelayReset),
        (Video, ">", OpenNext),
        (Image, "1", ToggleImageSize),
        (Image, "ctrl-1", RatePhoto1),
        (Audio, "pageup", PrevChapter),
        (Video, "up", SeekForwardLarge),
        (Video, "0", VolumeUp),
    ] {
        assert_eq!(route(&mpv, c, k), Route::Command(want));
    }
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
        ["f1", "f2", "f3", "f4"].map(String::from).to_vec(),
    );
    assert_eq!(map.import(data).err(), Some(Error::TooMany));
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
    assert_eq!(
        map.edit(PhotoAdvance, Video, Edit::Disable).err(),
        Some(Error::Unavailable)
    );
    assert_eq!(
        map.edit(CycleAspect, Video, Edit::Replace("ctrl-alt-j"))
            .err(),
        Some(Error::Unavailable)
    );
    assert_eq!(
        (route(&map, Image, "c"), route(&map, Video, "c")),
        (Route::Blocked, Route::Command(CycleAspect))
    );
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
    for (c, k, want) in [
        (Video, "f8", FrameForward),
        (Audio, "f8", TogglePause),
        (Document, "f8", TogglePause),
        (Video, "f9", FrameForward),
    ] {
        assert_eq!(route(&map, c, k), Route::Command(want));
    }
    assert!(map.conflicts().iter().any(|c| c.command == TogglePause
        && c.content == Video
        && c.with == Blocker::Command(FrameForward)));
    edit_ok(&mut map, FrameForward, Video, Edit::Reset);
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
        edit_ok(&mut map, FrameForward, Video, Edit::Add(spec));
    }
    assert_eq!(
        map.edit(FrameForward, Video, Edit::Add("f11")).err(),
        Some(Error::TooMany)
    );
    edit_ok(&mut map, FrameForward, Video, Edit::Remove("f9"));
    assert_eq!(
        (route(&map, Video, "f9"), route(&map, Video, "f8")),
        (Route::Unbound, Route::Command(FrameForward))
    );
    assert_eq!(
        map.export().unwrap().extra_bindings["frame_forward"],
        ["f8", "f10"]
    );
    edit_ok(&mut map, FrameForward, Video, Edit::Disable);
    map.confirm(map.switch(Scheme::PotPlayer)).unwrap();
    assert_eq!(route(&map, Video, "f"), Route::Unbound);
    edit_ok(&mut map, FrameForward, Video, Edit::Reset);
    assert_eq!(route(&map, Video, "f"), Route::Command(FrameForward));
    assert_eq!(map.export().unwrap().scheme, Scheme::PotPlayer);
}

#[test]
fn exporting_a_scoped_edit_never_changes_an_unrelated_window_or_content() {
    let mut map = Keymap::default();
    set(&mut map, TogglePause, Video, "f10");
    assert_eq!(map.export(), Err(Error::Scoped));
    assert_eq!(map.export_for(Audio), Keymap::default().export_for(Audio));
    assert_eq!(
        map.export_for(Video).unwrap().overrides["toggle_pause"],
        "f10"
    );
    assert_eq!(route(&map, Video, "f10"), Route::Command(TogglePause));
    assert_eq!(route(&map, Audio, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Document, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Image, "space"), Route::Command(PhotoAdvance));
}

#[test]
fn scoped_roundtrip_retains_a_user_disabled_opt_in_gesture() {
    let mut map = Keymap::default();
    edit_ok(&mut map, HoldSpeedBoost, Video, Edit::Disable);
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
    assert!(
        restored.customized(HoldSpeedBoost, Video) && !restored.customized(HoldSpeedBoost, Audio)
    );
    assert_eq!(
        restored
            .import_for(
                Audio,
                Bindings {
                    scheme: Scheme::Iina,
                    ..Bindings::default()
                }
            )
            .err(),
        Some(Error::Scoped)
    );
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
    for (c, k, want) in [
        (Video, "f8", TogglePause),
        (Video, "f10", TogglePause),
        (Image, "f9", PhotoAdvance),
        (Audio, "space", TogglePause),
    ] {
        assert_eq!(route(&map, c, k), Route::Command(want));
    }
    imported
        .overrides
        .insert("plugin:sample:action".into(), "f7".into());
    assert_eq!(map.import_for(Video, imported).err(), Some(Error::Scoped));
    assert_eq!(route(&map, Video, "f10"), Route::Command(TogglePause));
}

#[test]
fn an_extra_does_not_promote_the_current_default_to_a_permanent_primary() {
    let mut map = Keymap::default();
    edit_ok(&mut map, FrameForward, Video, Edit::Add("f8"));
    let saved = map.export().unwrap();
    assert!(!saved.overrides.contains_key("frame_forward"));
    assert_eq!(saved.extra_bindings["frame_forward"], ["f8"]);
    map.confirm(map.switch(Scheme::PotPlayer)).unwrap();
    assert_eq!(map.recorded(FrameForward, Video), ["f", "f8"]);
    assert_eq!(route(&map, Video, "."), Route::Command(SubDelayForward));
    edit_ok(&mut map, FrameForward, Video, Edit::Remove("f8"));
    assert_eq!(map.recorded(FrameForward, Video), ["f"]);
    assert!(!map.customized(FrameForward, Video));
}

#[test]
fn reset_all_clears_keyboard_customizations_and_keeps_scheme_and_gestures() {
    let mut map = Keymap::new(Host::CURRENT, Scheme::PotPlayer);
    assert!(!map.reset_all());
    let stale = map.edit(ToggleMute, Video, Edit::Replace("f8")).unwrap();
    set(&mut map, TogglePause, Video, "f9");
    edit_ok(&mut map, FrameForward, Video, Edit::Add("f10"));
    map.confirm(
        map.edit_gesture(Video, Gesture::Middle, Some(GestureAction::Mute))
            .unwrap(),
    )
    .unwrap();
    assert!(map.customized(TogglePause, Video) && map.customized(FrameForward, Video));
    let pending_after_edits = map.edit(ToggleMute, Audio, Edit::Replace("f11")).unwrap();
    assert!(map.reset_all() && !map.reset_all());
    assert_eq!(
        (map.confirm(stale), map.confirm(pending_after_edits)),
        (Err(Error::Stale), Err(Error::Stale))
    );
    assert_eq!(map.scheme(), Scheme::PotPlayer);
    assert!(!map.customized(TogglePause, Video) && !map.customized(FrameForward, Video));
    assert_eq!(route(&map, Video, "space"), Route::Command(TogglePause));
    assert_eq!(route(&map, Video, "f"), Route::Command(FrameForward));
    assert_eq!(
        (route(&map, Video, "f9"), route(&map, Video, "f10")),
        (Route::Unbound, Route::Unbound)
    );
    assert_eq!(
        map.gesture(Video, Gesture::Middle),
        Some(GestureAction::Mute)
    );
}
