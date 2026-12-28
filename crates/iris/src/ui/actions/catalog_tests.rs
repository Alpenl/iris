//! Independent expectations for the catalog, the GPUI resolver and live hints.
use super::*;
use crate::ui::{build_root_key_context, viewport::build_viewport_key_context};
use gpui::{KeyContext, Keystroke};
use iris_core::keymap::{
    KeymapScheme, SCOPE_ALL, SCOPE_AUDIO, SCOPE_DOCUMENT, SCOPE_IDLE, SCOPE_IMAGE, SCOPE_VIDEO,
};
use iris_core::library::Kind;

fn profile(id: &str) -> (u8, ShortcutTrigger) {
    use ShortcutTrigger::*;
    const AV: u8 = SCOPE_AUDIO | SCOPE_VIDEO;
    const VISUAL: u8 = SCOPE_IMAGE | SCOPE_VIDEO;
    match id {
        "toggle_pause" => (AV | SCOPE_DOCUMENT, Press),
        "seek_forward" => (AV, TapOrHold),
        "speed_up" | "speed_down" => (AV, SpeedRamp),
        "hold_speed_boost" => (AV, Hold),
        "seek_back"
        | "seek_back_large"
        | "seek_forward_large"
        | "volume_up"
        | "volume_down"
        | "audio_delay_back"
        | "audio_delay_forward" => (AV, Step),
        "reset_speed"
        | "toggle_loop"
        | "cycle_playback_mode"
        | "cycle_ab_loop"
        | "clear_ab_loop"
        | "prev_chapter"
        | "next_chapter"
        | "next_highlight"
        | "play_highlights"
        | "note_highlight"
        | "jump_to_time"
        | "add_time_marker"
        | "prev_time_marker"
        | "next_time_marker"
        | "toggle_mute"
        | "toggle_subs"
        | "cycle_audio"
        | "audio_delay_reset" => (AV, Press),
        "frame_back" | "frame_forward" | "sub_delay_back" | "sub_delay_forward" => {
            (SCOPE_VIDEO, Step)
        }
        "cycle_sub"
        | "sub_seek_prev"
        | "sub_seek_next"
        | "sub_delay_reset"
        | "load_subtitle"
        | "cycle_aspect"
        | "video_window_fit"
        | "video_window_half"
        | "video_window_actual"
        | "video_window_one_half"
        | "video_window_double" => (SCOPE_VIDEO, Press),
        "zoom_in" | "zoom_out" => (VISUAL, Step),
        "rotate_cw" | "rotate_ccw" | "toggle_hflip" | "toggle_vflip" | "fit_image" => {
            (VISUAL, Press)
        }
        "photo_peek" => (SCOPE_IMAGE, Hold),
        "photo_prev" | "photo_next" => (SCOPE_IMAGE, Step),
        "photo_advance" | "toggle_image_size" | "toggle_filmstrip" | "toggle_slideshow"
        | "photo_shuffle" | "photo_gallery" | "photo_compare" | "photo_keep_view"
        | "clear_photo_rating" | "rate_photo_1" | "rate_photo_2" | "rate_photo_3"
        | "rate_photo_4" | "rate_photo_5" | "photo_reject" | "photo_trash" | "photo_undo"
        | "photo_redo" => (SCOPE_IMAGE, Press),
        "ui_size_up" | "ui_size_down" => (SCOPE_ALL, Step),
        "open_prev"
        | "open_next"
        | "toggle_favorite"
        | "toggle_info"
        | "toggle_stats_hud"
        | "open_file"
        | "open_folder"
        | "open_url"
        | "refresh_directory"
        | "toggle_search"
        | "take_screenshot"
        | "new_window"
        | "ui_size_reset"
        | "toggle_window_frame"
        | "toggle_portrait_window"
        | "open_palette"
        | "open_settings"
        | "cycle_preset"
        | "toggle_privacy_mode"
        | "quit"
        | "toggle_directory"
        | "toggle_fullscreen"
        | "fullscreen_display_1"
        | "fullscreen_display_2"
        | "cycle_window_size"
        | "toggle_always_on_top" => (SCOPE_ALL, Press),
        _ => panic!("unreviewed action {id}"),
    }
}

fn surface(scope: u8, modal: bool, typing: bool) -> [KeyContext; 2] {
    let kind = match scope {
        SCOPE_VIDEO => Some(Kind::Video),
        SCOPE_AUDIO => Some(Kind::Audio),
        SCOPE_IMAGE => Some(Kind::Photo),
        SCOPE_IDLE | SCOPE_DOCUMENT => None,
        _ => panic!("invalid test surface"),
    };
    let mut viewport = build_viewport_key_context(modal, false, typing, kind, false);
    if scope == SCOPE_DOCUMENT {
        viewport.add("Document");
    }
    [build_root_key_context(false, modal, typing), viewport]
}

fn resolve(cx: &App, context: &[KeyContext], key: &str) -> Vec<KeyBinding> {
    let key = keymap::gpui_binding(key).unwrap();
    let key = Keystroke::parse_with_os(&key, cx.platform_info().os).unwrap();
    let (hits, pending) = cx
        .key_bindings()
        .borrow()
        .bindings_for_input(&[key], context);
    assert!(!pending);
    hits.into_iter().collect()
}

#[test]
fn every_scheme_resolves_one_action_per_surface_and_matches_the_displayed_binding() {
    crate::with_test_app(|cx| {
        for &scheme in KeymapScheme::ALL {
            let mut keys = Keymap::default();
            keys.scheme = scheme;
            rebind_keys(cx, &keys);
            for entry in keymap::actions() {
                let id = entry.id;
                let (mask, trigger) = profile(id);
                assert_eq!(entry.scope_mask(), mask, "{id}");
                assert_eq!(shortcut_trigger(id), trigger, "{id}");
                let default = entry.key_for_scheme(scheme);
                let action = action_for_id(id, default).unwrap();
                assert_eq!(binding_trigger(&*action), Some(trigger), "{id}");
                for scope in [
                    SCOPE_AUDIO,
                    SCOPE_VIDEO,
                    SCOPE_IMAGE,
                    SCOPE_DOCUMENT,
                    SCOPE_IDLE,
                ] {
                    let active = !default.is_empty() && mask & scope != 0;
                    let label = keys.key_hint_string(id, scope, platform::IS_MACOS);
                    assert_eq!(
                        label,
                        active
                            .then(|| keymap::format_keystroke_display(default, platform::IS_MACOS)),
                        "{scheme:?} {id} scope {scope}"
                    );
                    if default.is_empty() {
                        continue;
                    }
                    let hits = resolve(cx, &surface(scope, false, false), default);
                    let matched = hits.iter().any(|hit| action.partial_eq(hit.action()));
                    assert_eq!(matched, active, "{scheme:?} {id} scope {scope} {hits:?}");
                    if active {
                        assert_eq!(hits.len(), 1, "duplicate {scheme:?} {id} {hits:?}");
                    }
                    if mask != SCOPE_ALL {
                        for (modal, typing) in [(true, false), (false, true)] {
                            let hits = resolve(cx, &surface(scope, modal, typing), default);
                            assert!(
                                !hits.iter().any(|hit| action.partial_eq(hit.action())),
                                "{id} {hits:?}"
                            );
                        }
                    }
                }
            }
        }
    });
}

#[test]
fn unavailable_plugin_and_preset_release_claims_and_recover_without_editing_saved_keys() {
    let mut saved = Keymap::default();
    saved
        .import_json(
            r#"{
        "scheme":"iris_default",
        "overrides":{"plugin:demo:toggle":"space","preset:cinema":"right"}
    }"#,
        )
        .unwrap();
    let original = saved.clone();
    crate::with_test_app(|cx| {
        for available in [true, false, true] {
            let keys = saved.for_available_targets(|_| available);
            rebind_keys(cx, &keys);
            for scope in [SCOPE_AUDIO, SCOPE_VIDEO, SCOPE_IMAGE] {
                for (key, configured, fallback) in [
                    (
                        "space",
                        "plugin:demo:toggle",
                        if scope == SCOPE_IMAGE {
                            "photo_advance"
                        } else {
                            "toggle_pause"
                        },
                    ),
                    (
                        "right",
                        "preset:cinema",
                        if scope == SCOPE_IMAGE {
                            "photo_next"
                        } else {
                            "seek_forward"
                        },
                    ),
                ] {
                    let hits = resolve(cx, &surface(scope, false, false), key);
                    assert_eq!(hits.len(), 1);
                    let action = hits[0].action();
                    if !available {
                        assert!(action_for_id(fallback, key).unwrap().partial_eq(action));
                    } else if key == "space" {
                        assert!(action.as_any().is::<TriggerPluginCommand>());
                    } else {
                        assert!(action.as_any().is::<ActivatePreset>());
                    }
                    for (id, shown) in [(configured, available), (fallback, !available)] {
                        assert_eq!(
                            keys.key_hint_string(id, scope, platform::IS_MACOS)
                                .is_some(),
                            shown,
                            "{id}"
                        );
                    }
                    assert!(resolve(cx, &surface(scope, false, true), key).is_empty());
                    assert!(resolve(cx, &surface(scope, true, false), key).is_empty());
                }
            }
        }
    });
    assert_eq!(saved, original);
}

#[test]
fn overlapping_dynamic_shortcuts_follow_the_available_owner_without_rewriting_the_map() {
    let mut saved = Keymap::default();
    saved
        .import_json(
            r#"{"scheme":"iris_default",
                "overrides":{"plugin:demo:play":"space","preset:cinema":"space"},
                "extra_bindings":{"plugin:demo:play":["f8"],"preset:cinema":["f8"]}}"#,
        )
        .unwrap();
    let original = saved.clone();
    assert!(
        saved.bindings().preset_bindings().is_empty()
            && saved.bindings().plugin_bindings().is_empty()
    );
    crate::with_test_app(|cx| {
        let video = surface(SCOPE_VIDEO, false, false);
        for (plugin, preset) in [
            (false, true),
            (true, true),
            (true, false),
            (false, false),
            (false, true),
        ] {
            let keys = saved.for_available_targets(|id| match id {
                "plugin:demo:play" => plugin,
                "preset:cinema" => preset,
                _ => panic!("unexpected dynamic target {id}"),
            });
            rebind_keys(cx, &keys);
            for key in ["space", "f8"] {
                let hits = resolve(cx, &video, key);
                match (plugin, preset) {
                    (true, true) => assert!(hits.is_empty()),
                    (true, false) => assert!(
                        matches!(&hits[..], [hit] if hit.action().as_any().is::<TriggerPluginCommand>())
                    ),
                    (false, true) => assert!(
                        matches!(&hits[..], [hit] if hit.action().as_any().is::<ActivatePreset>())
                    ),
                    (false, false) if key == "space" => assert!(
                        matches!(&hits[..], [hit] if hit.action().as_any().is::<TogglePause>())
                    ),
                    (false, false) => assert!(hits.is_empty()),
                }
            }
        }
    });
    assert_eq!(saved, original);
}

#[test]
fn photo_primary_action_owns_space_only_for_its_current_target() {
    use PhotoPrimaryAction::*;
    assert_eq!(photo_primary_action(false, false), Next);
    assert_eq!(photo_primary_action(false, true), ToggleAnimation);
    assert_eq!(photo_primary_action(true, false), StopSlideshow);
    assert_eq!(photo_primary_action(true, true), StopSlideshow);
    assert_eq!(shortcut_trigger("photo_advance"), ShortcutTrigger::Press);
}

#[test]
fn fixed_shortcuts_survive_unbinding_without_duplicate_native_quit() {
    let mut keys = Keymap::default();
    keys.import_json(
        r#"{
        "scheme":"iris_default",
        "overrides":{"toggle_info":"","open_palette":"","quit":""}
    }"#,
    )
    .unwrap();
    crate::with_test_app(|cx| {
        rebind_keys(cx, &keys);
        for (id, spec) in [
            ("toggle_info", "secondary-i"),
            ("open_palette", "secondary-shift-p"),
            ("reset_appearance", "secondary-alt-shift-r"),
            ("quit", "cmd-q"),
        ] {
            let shown = keys.key_hint_string(id, SCOPE_IMAGE, platform::IS_MACOS);
            if id == "quit" && !platform::IS_MACOS {
                assert!(shown.is_none());
                continue;
            }
            assert_eq!(
                shown,
                Some(keymap::format_keystroke_display(spec, platform::IS_MACOS))
            );
            let hits = resolve(cx, &surface(SCOPE_IMAGE, false, false), spec);
            assert_eq!(hits.len(), 1, "{id}");
            assert!(
                action_for_id(id, spec)
                    .unwrap()
                    .partial_eq(hits[0].action())
            );
        }
    });
}

#[test]
fn focused_editors_widgets_gallery_and_recorder_keep_their_keys() {
    crate::with_test_app(|cx| {
        rebind_keys(cx, &Keymap::default());
        let mut context = surface(SCOPE_VIDEO, false, true).to_vec();
        context.push(KeyContext::parse("MarkdownEditor").unwrap());
        for (key, command) in [
            ("secondary-s", &SaveMarkdown as &dyn Action),
            ("secondary-f", &FindMarkdown),
        ] {
            let hits = resolve(cx, &context, key);
            assert!(command.partial_eq(hits[0].action()));
            assert!(binding_trigger(hits[0].action()).is_none());
        }
        for (name, keys) in [
            ("WorkbenchRange", &["left", "right", "up", "down"][..]),
            ("WorkbenchButton", &["space", "enter"][..]),
            ("EpisodeButton", &["space", "enter"][..]),
            ("WorkbenchNavigation", &["tab", "shift-tab"][..]),
        ] {
            let mut context = surface(SCOPE_VIDEO, false, false).to_vec();
            context.push(KeyContext::parse(name).unwrap());
            for key in keys {
                assert!(resolve(cx, &context, key).is_empty(), "{name} {key}");
            }
        }
        let recorder = [build_root_key_context(true, true, true)];
        for spec in [
            "space",
            "enter",
            "tab",
            "secondary-s",
            "secondary-f",
            "secondary-q",
        ] {
            assert!(resolve(cx, &recorder, spec).is_empty());
        }
        let gallery = [
            build_root_key_context(false, false, false),
            KeyContext::parse("PhotoGallery").unwrap(),
        ];
        for spec in ["shift-g", "left", "right", "enter", "space", "delete"] {
            assert!(resolve(cx, &gallery, spec).is_empty(), "{spec}");
        }
        assert!(ExitFullscreen.partial_eq(resolve(cx, &gallery, "escape")[0].action()));
    });
}

#[test]
fn plugin_menu_dispatch_requires_the_same_live_installation() {
    let command = MenuPluginCommand::new("demo", "run", "first");
    assert!(command.matches_owner(Some("first")));
    assert!(!command.matches_owner(None));
    assert!(!command.matches_owner(Some("replacement")));
}
