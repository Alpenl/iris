//! Fast window-free UI contract tests: LRU thumbnail cache, `TextInput`
//! keyboard context firewall, 5-layer input priority stack (`ShortcutRecorder >
//! TextInput > Modal/Overlay Esc stack > Workspace/Viewport Keymap > Fullscreen Esc`),
//! and `PluginModal` async validation vs cancel lifecycles.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Point, RenderImage, px};
use image::{Frame, RgbaImage};
use iris_api::{PluginModal, Widget};
use iris_core::media_uri::MediaUri;

use super::chrome::DirectoryPopup;
use super::context_menu::{ContextMenu, ContextTarget};
use super::kit::text_buffer::{TextInputBuffers, TextInputState};
use super::overlays::OverlayState;
use super::popover::PopoverSelection;
use super::state::{
    BuiltinDialog, EscapeStep, MAX_THUMB_CACHE, MAX_THUMB_CONCURRENT, PluginFormLayer, PopoverKind,
    SettingsTab, ThumbCache,
};

fn dummy_img() -> Arc<RenderImage> {
    Arc::new(RenderImage::new([Frame::new(RgbaImage::new(1, 1))]))
}

fn sample_plugin_modal() -> PluginModal {
    PluginModal {
        id: "demo-auth".into(),
        title: "连接远程源".into(),
        subtitle: None,
        submit_label: Some("连接".into()),
        cancel_label: Some("取消".into()),
        secondary_actions: Vec::new(),
        status: None,
        timer: None,
        widgets: vec![
            Widget::Input {
                id: "url".into(),
                label: Some("地址".into()),
                value: "https://dav.example.com".into(),
                placeholder: String::new(),
                secret: false,
                action_id: None,
                visible_when: None,
            },
            Widget::Input {
                id: "pass".into(),
                label: Some("密码".into()),
                value: String::new(),
                placeholder: String::new(),
                secret: true,
                action_id: None,
                visible_when: None,
            },
            Widget::Toggle {
                id: "ro".into(),
                label: "只读".into(),
                checked: true,
                action_id: None,
                visible_when: None,
            },
        ],
        width: None,
        max_height: None,
        hide_footer: false,
    }
}

#[test]
fn thumb_cache_enforces_concurrency_and_lru_eviction() {
    let mut cache = ThumbCache::default();
    let uris: Vec<MediaUri> = (0..(MAX_THUMB_CACHE + 4))
        .map(|i| MediaUri::Local(PathBuf::from(format!("/p/{i}.jpg"))))
        .collect();
    cache.enqueue_window(uris[..8].to_vec());
    let first = cache.pop_next_batch();
    assert_eq!(first.len(), MAX_THUMB_CONCURRENT);
    assert!(cache.pop_next_batch().is_empty());
    for (job, u) in first {
        cache.finish(job, u, None, Some(dummy_img()));
    }
    for u in &uris[3..MAX_THUMB_CACHE] {
        cache.enqueue_window(vec![u.clone()]);
        for (job, n) in cache.pop_next_batch() {
            cache.finish(job, n, None, Some(dummy_img()));
        }
    }
    cache.enqueue_window(vec![uris[0].clone()]);
    assert!(cache.pop_next_batch().is_empty());
    for u in &uris[MAX_THUMB_CACHE..] {
        cache.enqueue_window(vec![u.clone()]);
        for (job, n) in cache.pop_next_batch() {
            cache.finish(job, n, None, Some(dummy_img()));
        }
    }
    assert!(cache.get(&uris[0]).is_some());
    assert!(cache.get(&uris[1]).is_none());
}

#[test]
fn gallery_pins_a_large_viewport_and_reuses_overlap_before_shrinking_back() {
    let mut cache = ThumbCache::default();
    let screen = MAX_THUMB_CACHE + 32;
    let uris: Vec<_> = (0..=screen)
        .map(|i| MediaUri::Local(PathBuf::from(format!("{i}.jpg"))))
        .collect();
    cache.enqueue_window(uris[..screen].to_vec());
    loop {
        let batch = cache.pop_next_batch();
        if batch.is_empty() {
            break;
        }
        assert!(batch.len() <= MAX_THUMB_CONCURRENT);
        for (job, uri) in batch {
            assert!(cache.finish(job, uri, None, Some(dummy_img())));
        }
    }
    assert!(uris[..screen].iter().all(|u| cache.get(u).is_some()));
    cache.enqueue_window(uris[1..].to_vec());
    let batch = cache.pop_next_batch();
    assert_eq!(batch.len(), 1);
    for (job, uri) in batch {
        assert!(cache.finish(job, uri, None, Some(dummy_img())));
    }
    assert!(cache.get(&uris[0]).is_none());
    assert!(uris[1..].iter().all(|u| cache.get(u).is_some()));
    cache.enqueue_window(vec![uris[1].clone()]);
    assert!(cache.get(&uris[1]).is_some());
    assert_eq!(
        uris.iter().filter(|u| cache.get(u).is_some()).count(),
        MAX_THUMB_CACHE
    );
}

#[test]
fn thumb_cache_reuses_the_same_request_across_consecutive_windows() {
    let mut cache = ThumbCache::default();
    let uri = MediaUri::Local(PathBuf::from("/p/a.jpg"));
    cache.enqueue_window(vec![uri.clone()]);
    let (job, pending) = cache.pop_next_batch().pop().unwrap();
    cache.enqueue_window(vec![uri.clone()]);
    assert!(cache.pop_next_batch().is_empty());
    assert!(cache.finish(job, pending, None, Some(dummy_img())));
    assert!(cache.pop_next_batch().is_empty());
    assert!(cache.get(&uri).is_some());
}

#[test]
fn photo_ratings_only_dispatch_in_an_unblocked_photo_viewport() {
    use super::actions::{
        RatePhoto, RedoPhotoMark, TogglePhotoRejection, UndoPhotoMark, runtime_bindings,
    };
    use super::viewport::build_viewport_key_context;
    use gpui::Action;
    use iris_core::keymap::{Keymap, KeymapScheme, PHOTO_RATING_ACTIONS};
    use iris_core::library::Kind;

    crate::with_test_app(|cx| {
        for &scheme in KeymapScheme::ALL {
            let mut keymap = Keymap::default();
            keymap.scheme = scheme;
            let bindings = runtime_bindings(&keymap, cx);
            let verify = |action: &dyn Action, id: &str| {
                let binding = bindings
                    .iter()
                    .find(|b| action.partial_eq(b.action()))
                    .unwrap();
                let matches = |blocked, popup, text, kind| {
                    let viewport = build_viewport_key_context(blocked, popup, text, kind, true);
                    binding.predicate().unwrap().depth_of(&[viewport]).is_some()
                };
                assert!(matches(false, false, false, Some(Kind::Photo)), "{id}");
                assert!(!matches(true, false, false, Some(Kind::Photo)));
                assert!(!matches(false, true, false, Some(Kind::Photo)));
                assert!(!matches(false, false, true, Some(Kind::Photo)));
                for kind in [None, Some(Kind::Audio), Some(Kind::Video)] {
                    assert!(!matches(false, false, false, kind), "{id} {kind:?}");
                }
            };
            for (rating, id) in PHOTO_RATING_ACTIONS.iter().enumerate() {
                verify(&RatePhoto(rating as u8), id);
            }
            verify(&UndoPhotoMark, "photo_undo");
            verify(&RedoPhotoMark, "photo_redo");
            verify(&TogglePhotoRejection, "photo_reject");
        }
    });
}

#[test]
fn text_input_context_firewall_tracks_focus() {
    let mut buf = TextInputBuffers::default();

    let cases = [
        (false, false, false, false, false, false),
        (false, false, true, false, false, false), // search closed -> ignored
        (true, false, true, false, false, true),   // search open + focused
        (false, false, false, true, false, true),  // palette focused
        (false, false, false, false, true, false), // form focused without active key
        (false, true, false, false, true, true),   // form focused with active key
    ];
    for (search_open, form_key, search, palette, form, expected) in cases {
        buf.search_open = search_open;
        if form_key {
            buf.select_form("url".into(), None);
        } else {
            buf.clear_active_form();
        }
        assert_eq!(buf.is_focused_given(search, palette, form), expected);
    }
}

#[test]
fn shortcut_recording_needs_visible_settings_and_recorder_focus() {
    let mut overlay = OverlayState {
        recording_shortcut: Some(super::state::RecordingShortcut {
            target_id: "toggle_pause".into(),
            mode: iris_app::ShortcutRecordMode::Replace(None),
        }),
        ..Default::default()
    };
    assert!(!overlay.is_recording(true));
    overlay.settings_open = true;
    assert!(!overlay.is_recording(false));
    assert!(overlay.is_recording(true));
}

#[test]
fn platform_primary_workspace_keys_preserve_text_editing() {
    use gpui::{Action, KeyContext, Keystroke};
    use iris_core::keymap::{
        Keymap, KeymapScheme, effective_gpui_context, find_action, reserved_shortcut,
    };

    use super::actions::{Quit, TakeScreenshot, runtime_bindings};

    let mut classic = Keymap::default();
    classic.scheme = KeymapScheme::MpvClassic;
    let (os, bindings, classic_bindings) = crate::with_test_app(|cx| {
        (
            cx.platform_info().os,
            runtime_bindings(&Keymap::default(), cx),
            runtime_bindings(&classic, cx),
        )
    });
    let typing = [
        KeyContext::parse("Workspace").unwrap(),
        KeyContext::parse("TextInput").unwrap(),
    ];
    for (id, action) in [
        ("quit", &Quit as &dyn Action),
        ("take_screenshot", &TakeScreenshot),
    ] {
        let entry = find_action(id).unwrap();
        let typed = Keystroke::parse_with_os(entry.default_key, os).unwrap();
        let binding = bindings
            .iter()
            .find(|binding| action.partial_eq(binding.action()))
            .unwrap();
        assert_eq!(binding.match_keystrokes(&[typed]), Some(false));
        assert!(binding.predicate().unwrap().depth_of(&typing).is_some());
        let classic_binding = classic_bindings
            .iter()
            .find(|binding| action.partial_eq(binding.action()))
            .unwrap();
        let typed = Keystroke::parse_with_os(&classic.effective_key(id), os).unwrap();
        assert_eq!(classic_binding.match_keystrokes(&[typed]), Some(false));
        assert!(
            classic_binding
                .predicate()
                .unwrap()
                .depth_of(&typing)
                .is_none()
        );
    }
    for key in ["secondary-p", "secondary-,", "secondary-o"] {
        assert_eq!(
            effective_gpui_context("Workspace", key),
            Some("Workspace && !Modal")
        );
    }
    for key in [
        "secondary-v",
        "secondary-x",
        "secondary-shift-left",
        "alt-e",
        "ctrl-alt-e",
    ] {
        assert_eq!(
            effective_gpui_context("Workspace", key),
            Some("Workspace && !TextInput && !Modal")
        );
    }
    assert_eq!(
        reserved_shortcut("secondary-alt-shift-r"),
        Some("reset_appearance")
    );

    // When a blocking modal is open (`[Workspace, Modal]`), single-key actions (`Tab`, `Enter`,
    // `Q`) and background workspace chords (`Ctrl+F`, `Ctrl+O`) are blocked, while `Esc` and
    // `Ctrl+Q` continue to work.
    let modal_ctx = [
        KeyContext::parse("Workspace").unwrap(),
        KeyContext::parse("Modal").unwrap(),
    ];
    for action in [
        &super::actions::ToggleDirectory as &dyn Action,
        &super::actions::CycleWindowSize,
        &super::actions::ToggleSearch,
        &super::actions::OpenFile,
        &super::actions::OpenCommandPalette,
        &TakeScreenshot,
    ] {
        let binding = bindings
            .iter()
            .find(|b| action.partial_eq(b.action()))
            .unwrap();
        assert!(binding.predicate().unwrap().depth_of(&modal_ctx).is_none());
    }
    let cycle_binding = bindings
        .iter()
        .find(|b| super::actions::CycleWindowSize.partial_eq(b.action()))
        .unwrap();
    assert_eq!(
        cycle_binding.match_keystrokes(&[Keystroke::parse("enter").unwrap()]),
        Some(false)
    );
    assert!(
        cycle_binding
            .predicate()
            .unwrap()
            .depth_of(&typing)
            .is_none()
    );
    let classic_quit = classic_bindings
        .iter()
        .find(|b| Quit.partial_eq(b.action()))
        .unwrap();
    assert!(
        classic_quit
            .predicate()
            .unwrap()
            .depth_of(&modal_ctx)
            .is_none()
    );
    for allowed in [
        &Quit as &dyn Action,
        &super::actions::ExitFullscreen,
        &super::actions::ResetAppearance,
    ] {
        let binding = bindings
            .iter()
            .find(|b| allowed.partial_eq(b.action()))
            .unwrap();
        assert!(binding.predicate().unwrap().depth_of(&modal_ctx).is_some());
    }
}

#[test]
fn recorded_shifted_symbols_match_runtime_bindings() {
    use gpui::{Action, Keystroke};
    use iris_core::keymap::{Keymap, format_keystroke_display, normalize_gpui_keystroke};

    use super::actions::{TakeScreenshot, TriggerPluginCommand, runtime_bindings};

    let mut keymap = Keymap::default();
    keymap.overrides.extend([
        ("take_screenshot".into(), "secondary-shift-/".into()),
        ("plugin:demo:command".into(), "secondary-shift--".into()),
    ]);
    let (os, bindings) =
        crate::with_test_app(|cx| (cx.platform_info().os, runtime_bindings(&keymap, cx)));
    let plugin = TriggerPluginCommand {
        plugin_id: "demo".into(),
        command_id: "command".into(),
    };
    for (action, glyph, base) in [
        (&TakeScreenshot as &dyn Action, "?", "/"),
        (&plugin, "_", "-"),
    ] {
        // GPUI reports the shifted glyph with Shift cleared on all supported platforms.
        let typed = Keystroke::parse_with_os(&format!("secondary-{glyph}"), os).unwrap();
        let recorded = normalize_gpui_keystroke(
            &typed.key,
            typed.modifiers.platform,
            typed.modifiers.control,
            typed.modifiers.alt,
            typed.modifiers.shift,
        )
        .unwrap();
        assert_eq!(recorded, format!("secondary-shift-{base}"));
        assert_eq!(
            format_keystroke_display(&recorded, false),
            format!("Ctrl+Shift+{base}"),
        );
        assert_eq!(
            format_keystroke_display(&recorded, true),
            format!("⇧⌘{base}"),
        );
        let binding = bindings
            .iter()
            .find(|binding| action.partial_eq(binding.action()))
            .unwrap();
        assert_eq!(binding.match_keystrokes(&[typed]), Some(false));
        let unshifted = Keystroke::parse_with_os(&format!("secondary-{base}"), os).unwrap();
        assert_eq!(binding.match_keystrokes(&[unshifted]), None);
    }
}

#[test]
fn overlay_mutual_exclusion_and_escape_priority_never_skip_or_stall() {
    let mut ov = OverlayState::default();
    let mut buf = TextInputBuffers::default();

    // Mutual exclusion across player popovers, palette, context menu, and dialogs.
    ov.toggle_popover(PopoverKind::Speed);
    assert_eq!(ov.popover, Some(PopoverKind::Speed));
    ov.open_settings(Some(SettingsTab::Shortcuts));
    assert!(ov.settings_open && ov.popover.is_none());
    ov.recording_shortcut = Some(super::state::RecordingShortcut {
        target_id: "open_file".into(),
        mode: iris_app::ShortcutRecordMode::Replace(None),
    });
    ov.open_context_menu(ContextMenu {
        child: None,
        pos: Point::new(px(4.), px(4.)),
        target: ContextTarget::Viewport,
    });
    assert!(ov.context_menu.is_some() && ov.settings_open && ov.recording_shortcut.is_some());
    ov.open_dialog(BuiltinDialog::OpenUrl);
    ov.dialog_error = Some("err".into());
    ov.open_context_menu(ContextMenu {
        child: None,
        pos: Point::new(px(6.), px(6.)),
        target: ContextTarget::Viewport,
    });
    assert!(ov.context_menu.is_some() && ov.dialog.is_none() && ov.dialog_error.is_none());
    assert!(ov.toggle_palette());
    assert!(ov.palette_open && ov.context_menu.is_none());
    ov.open_context_menu(ContextMenu {
        child: None,
        pos: Point::new(px(8.), px(8.)),
        target: ContextTarget::Viewport,
    });
    assert!(ov.context_menu.is_some() && !ov.palette_open);
    ov.open_dialog(BuiltinDialog::OpenUrl);
    assert!(ov.dialog.is_some() && ov.context_menu.is_none());

    // Stack all layers simultaneously and peel them one by one via `Esc`
    // in exact reverse Z-Order (Layer 3 modals above Layer 2 overlays).
    ov.dir_popup = DirectoryPopup::Manual;
    ov.info_open = true;
    ov.popover = Some(PopoverKind::More);
    ov.settings_open = true;
    ov.palette_open = true;
    buf.palette_input = TextInputState::with_text("speed");
    ov.context_menu = Some(ContextMenu {
        child: None,
        pos: Point::new(px(10.), px(10.)),
        target: ContextTarget::Viewport,
    });
    ov.dialog = Some(BuiltinDialog::OpenUrl);
    buf.select_form("url".into(), None);
    ov.recording_shortcut = Some(super::state::RecordingShortcut {
        target_id: "open_file".into(),
        mode: iris_app::ShortcutRecordMode::Replace(None),
    });
    buf.search_open = true;
    buf.search_input = TextInputState::with_text("clip");

    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::CancelRecording
    );
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::Floating, false, true),
        EscapeStep::CancelPluginModal
    );
    let expected_tail = [
        EscapeStep::CloseBuiltinDialog,
        EscapeStep::ClosePalette,
        EscapeStep::CloseContextMenu,
        EscapeStep::ClosePopover,
        EscapeStep::ClearSearchText,
        EscapeStep::CloseSearch,
        EscapeStep::CloseDirPopup,
        EscapeStep::ExitFullscreen,
    ];
    for step in expected_tail {
        assert_eq!(
            ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, true),
            step
        );
    }
    // Fullscreen Esc exits fullscreen while keeping Media Info open (#319);
    // once windowed, Esc closes an unpinned Media Info panel.
    assert!(ov.info_open);
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, false),
        EscapeStep::CloseInfo
    );
    assert!(!ov.info_open);
    // Pinned Media Info stays open on Esc in both fullscreen and windowed modes (#319).
    ov.info_open = true;
    ov.info_pinned = true;
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, true),
        EscapeStep::ExitFullscreen
    );
    assert!(ov.info_open);
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, false),
        EscapeStep::Noop
    );
    assert!(ov.info_open);
    assert!(buf.palette_input.is_empty() && buf.search_input.is_empty());
}

#[test]
fn modal_refresh_keeps_the_chosen_field_and_never_resurrects_a_blurred_input() {
    let mut buffers = TextInputBuffers::default();
    let modal = sample_plugin_modal();
    let current = Some(("demo", &modal, 1));
    assert!(buffers.sync_plugin_modal(current));
    let key = "modal:demo:demo-auth:pass";
    buffers.select_form(key.into(), None);
    buffers
        .form_fields
        .get_mut(key)
        .unwrap()
        .replace_and_mark_utf16(None, "中", None);
    assert!(!buffers.sync_plugin_modal(current));
    assert_eq!(buffers.active_form_key(), Some(key));
    assert!(buffers.form_fields[key].marked_range.is_some());

    buffers.clear_active_form();
    assert!(!buffers.sync_plugin_modal(current));
    assert_eq!(buffers.active_form_key(), None);
    buffers.select_form("sb:demo:other".into(), None);
    assert!(!buffers.sync_plugin_modal(current));
    assert_eq!(buffers.active_form_key(), Some("sb:demo:other"));

    let mut replacement = modal.clone();
    replacement.id = "other".into();
    assert!(!buffers.is_current_modal(2));
    assert!(buffers.sync_plugin_modal(Some(("demo", &replacement, 2))));
    assert!(!buffers.form_fields.contains_key(key));
    assert_eq!(buffers.active_form_key(), Some("modal:demo:other:url"));
}

#[test]
fn plugin_modal_async_submit_retains_inputs_until_close_or_cancel() {
    let mut modal_state = iris_app::PluginModalState::default();
    let mut buf = TextInputBuffers::default();
    let modal = sample_plugin_modal();
    buf.form_fields
        .insert("sb:notes:draft".into(), TextInputState::with_text("keep"));

    assert!(buf.sync_plugin_modal(Some(("demo.src", &modal, 1))));
    buf.form_fields.insert(
        "modal:demo.src:demo-auth:url".into(),
        TextInputState::with_text("https://nas.local:5006"),
    );
    buf.form_fields.insert(
        "modal:demo.src:demo-auth:pass".into(),
        TextInputState::with_text("bad-pass"),
    );

    // 1. Submit marks submitting state, debounces rapid re-click, and preserves inputs.
    let vals = modal_state
        .begin_submit(1, buf.collect_modal_values("demo.src", &modal))
        .expect("first submit proceeds");
    assert_eq!(
        vals.get("url").map(String::as_str),
        Some("https://nas.local:5006")
    );
    assert_eq!(vals.get("pass").map(String::as_str), Some("bad-pass"));
    assert_eq!(vals.get("ro").map(String::as_str), Some("true"));
    assert!(
        modal_state
            .begin_submit(1, buf.collect_modal_values("demo.src", &modal),)
            .is_none()
    );

    // Validation error (Toast or re-sent same-id OpenModal): user's inputs stay intact!
    modal_state.fail_submission_for(1, None);
    assert!(!buf.sync_plugin_modal(Some(("demo.src", &modal, 1))));
    assert_eq!(
        buf.form_fields["modal:demo.src:demo-auth:url"].text(),
        "https://nas.local:5006"
    );
    assert_eq!(
        buf.form_fields["modal:demo.src:demo-auth:pass"].text(),
        "bad-pass"
    );

    // 2. Retry succeeds and plugin emits `CloseModal` -> cleans `modal:*`, keeps `sb:*`.
    assert!(
        modal_state
            .begin_submit(1, buf.collect_modal_values("demo.src", &modal),)
            .is_some()
    );
    modal_state.on_cancel();
    buf.clear_modal_fields();
    assert!(!modal_state.is_submitting(1));
    assert!(!buf.form_fields.keys().any(|k| k.starts_with("modal:")));
    assert_eq!(buf.form_fields["sb:notes:draft"].text(), "keep");

    // 3. Re-open, submit (simulating hung plugin), then `ModalCancel` -> cleans `modal:*`.
    assert!(buf.sync_plugin_modal(Some(("demo.src", &modal, 2))));
    assert!(
        modal_state
            .begin_submit(2, buf.collect_modal_values("demo.src", &modal),)
            .is_some()
    );
    modal_state.on_cancel();
    buf.clear_modal_fields();
    assert!(!modal_state.is_submitting(2));
    assert!(buf.active_form_key().is_none());
    assert!(!buf.form_fields.keys().any(|k| k.starts_with("modal:")));
}

#[test]
fn inline_destructive_confirmation_arms_confirms_and_expires() {
    use std::time::{Duration, Instant};

    let mut ov = OverlayState::default();
    let t0 = Instant::now();
    let ttl = Duration::from_secs(3);

    // First click arms confirmation instead of executing immediately.
    assert!(!ov.is_confirming("clear-queue", t0));
    assert!(!ov.confirm_or_arm("clear-queue", t0, ttl));
    assert!(ov.is_confirming("clear-queue", t0 + Duration::from_secs(1)));

    // Different key replaces pending confirmation safely.
    assert!(!ov.confirm_or_arm("clear-recent", t0 + Duration::from_secs(1), ttl));
    assert!(!ov.is_confirming("clear-queue", t0 + Duration::from_secs(1)));
    assert!(ov.is_confirming("clear-recent", t0 + Duration::from_secs(2)));

    // Second click within TTL confirms and clears pending state.
    assert!(ov.confirm_or_arm("clear-recent", t0 + Duration::from_secs(2), ttl));
    assert!(!ov.is_confirming("clear-recent", t0 + Duration::from_secs(2)));

    // Expired confirmation requires arming again.
    assert!(!ov.confirm_or_arm("clear-progress", t0, ttl));
    assert!(!ov.is_confirming("clear-progress", t0 + ttl));
    assert!(!ov.confirm_or_arm("clear-progress", t0 + ttl, ttl));

    // close_all clears any armed confirmation.
    ov.close_all();
    assert!(!ov.is_confirming("clear-progress", t0 + ttl + Duration::from_secs(1)));
}

#[test]
fn plugin_modal_feedback_clears_inline_error_on_non_text_edit() {
    let mut modal_state = iris_app::PluginModalState::default();
    let buf = TextInputBuffers::default();
    let modal = sample_plugin_modal();
    assert!(
        modal_state
            .begin_submit(1, buf.collect_modal_values("demo.src", &modal),)
            .is_some()
    );
    assert!(modal_state.fail_submission_for(1, Some("验证失败")));
    assert!(modal_state.error().is_some());
    modal_state.on_edit();
    assert!(!modal_state.is_submitting(1));
    assert!(modal_state.error().is_none());
}

#[test]
fn five_layer_input_priority_stack_enforces_recorder_text_modal_workspace_and_fullscreen_order() {
    use gpui::{Action, KeyContext};
    use iris_core::keymap::Keymap;
    use iris_core::library::Kind;

    use super::actions::{
        ExitFullscreen, OpenCommandPalette, OpenFile, ResetAppearance, ToggleFullscreen,
        TogglePause, ToggleSearch, runtime_bindings,
    };
    use super::build_root_key_context;
    use super::viewport::build_viewport_key_context;

    let bindings = crate::with_test_app(|cx| runtime_bindings(&Keymap::default(), cx));
    let matches_ctx = |action: &dyn Action, ctx: &[KeyContext]| {
        bindings
            .iter()
            .filter(|b| action.partial_eq(b.action()))
            .any(|b| b.predicate().is_none_or(|p| p.depth_of(ctx).is_some()))
    };

    // Layer 1: `ShortcutRecorder` (`[ShortcutRecorder TextInput, Overlay]`) intercepts workspace/
    // viewport bindings (including `ExitFullscreen`), while emergency `ResetAppearance`
    // (`Workspace || ShortcutRecorder`) remains reachable and passes through the recorder.
    let layer1 = [
        build_root_key_context(true, true, false),
        build_viewport_key_context(true, false, false, Some(Kind::Video), false),
    ];
    assert!(!matches_ctx(&TogglePause, &layer1));
    assert!(!matches_ctx(&OpenFile, &layer1));
    assert!(!matches_ctx(&ExitFullscreen, &layer1));
    assert!(matches_ctx(&ResetAppearance, &layer1));

    // Layer 2: Active `TextInput` (`[Workspace TextInput, Overlay]`) switches `#video` to `Overlay`
    // and blocks single-key workspace/viewport shortcuts (`Space` `TogglePause`, `F` `ToggleFullscreen`)
    // plus keymap `ExitFullscreen` (`Esc` routes through `TextField::on_key_down -> handle_escape`),
    // while keeping `safe_while_typing` chords (`⌘F`/`Ctrl+F` `ToggleSearch`) and `ResetAppearance` active.
    let layer2 = [
        build_root_key_context(false, false, true),
        build_viewport_key_context(false, false, true, Some(Kind::Video), false),
    ];
    assert!(!matches_ctx(&TogglePause, &layer2));
    assert!(!matches_ctx(&ToggleFullscreen, &layer2));
    assert!(matches_ctx(&ToggleSearch, &layer2));
    assert!(!matches_ctx(&ExitFullscreen, &layer2));
    assert!(matches_ctx(&ResetAppearance, &layer2));

    // Layer 3: Modal / ContextMenu / Palette / Popover (`[Workspace Modal, Overlay]`) switches `#video`
    // to `Overlay` and blocks background workspace/viewport shortcuts (`Space`, `Ctrl+O`, `Ctrl+P`)
    // while `ExitFullscreen` (`Esc` routed to `handle_escape`) peels overlays strictly before fullscreen exit.
    let layer3 = [
        build_root_key_context(false, true, false),
        build_viewport_key_context(true, false, false, Some(Kind::Video), false),
    ];
    assert!(!matches_ctx(&TogglePause, &layer3));
    assert!(!matches_ctx(&OpenFile, &layer3));
    assert!(!matches_ctx(&OpenCommandPalette, &layer3));
    assert!(matches_ctx(&ExitFullscreen, &layer3));
    assert!(matches_ctx(&ResetAppearance, &layer3));

    // Layer 4: Unobstructed `[Workspace, Viewport media=video]` dispatches full keymap actions.
    let layer4 = [
        build_root_key_context(false, false, false),
        build_viewport_key_context(false, false, false, Some(Kind::Video), false),
    ];
    assert!(matches_ctx(&TogglePause, &layer4));
    assert!(matches_ctx(&ToggleFullscreen, &layer4));
    assert!(matches_ctx(&OpenFile, &layer4));
    assert!(matches_ctx(&OpenCommandPalette, &layer4));

    // Only the unobstructed document surface accepts Play. It must not enable seeking.
    let mut document = [
        build_root_key_context(false, false, false),
        build_viewport_key_context(false, false, false, None, false),
    ];
    assert!(!matches_ctx(&TogglePause, &document));
    document[1].add("Document");
    assert!(matches_ctx(&TogglePause, &document));
    assert!(!matches_ctx(&super::actions::SeekBackwardExact, &document));
    document[1] = build_viewport_key_context(false, false, true, None, false);
    document[1].add("Document");
    assert!(!matches_ctx(&TogglePause, &document));

    // Layer 5: Fullscreen `Esc` exit fires ONLY after layers 1–3 have zero active recorders,
    // modals, popovers, sidebar form fields, or search inputs.
    let mut ov = OverlayState {
        settings_open: true,
        recording_shortcut: Some(super::state::RecordingShortcut {
            target_id: "toggle_pause".into(),
            mode: iris_app::ShortcutRecordMode::Replace(None),
        }),
        popover: Some(PopoverKind::Speed),
        ..Default::default()
    };
    let mut buf = TextInputBuffers::default();
    buf.search_open = true;
    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::CancelRecording
    );
    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::CloseSettings
    );
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, true),
        EscapeStep::ClosePopover
    );
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, true),
        EscapeStep::CloseSearch
    );
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, true),
        EscapeStep::ExitFullscreen
    );
}

#[test]
fn stream_meta_cleanup_clears_matching_plugin_or_source_and_variants_popover() {
    use iris_api::StreamVariant;
    use iris_app::ActiveStreamMeta;

    let sample_meta = || ActiveStreamMeta {
        resolved_child: None,
        folder_id: None,
        details: None,
        plugin_id: Some("plugin.demo".into()),
        source_id: Some("srv-a".into()),
        entry_id: Some("ep-1".into()),
        variants: vec![StreamVariant {
            id: "1080p".into(),
            label: "1080P".into(),
        }],
        active_variant: Some("1080p".into()),
    };

    let meta = sample_meta();
    let mut overlays = OverlayState {
        popover: Some(PopoverKind::Variants),
        popover_selection: Some(PopoverSelection {
            generation: 0,
            label: "selection".into(),
            action: super::popover::PopoverAction::SetSpeed(1.),
        }),
        ..Default::default()
    };

    assert!(!meta.matches_source(Some("plugin.other"), None));
    assert!(!meta.matches_source(Some("plugin.demo"), Some("srv-b")));
    assert!(meta.matches_source(Some("plugin.demo"), Some("srv-a")));
    assert!(meta.matches_source(Some("plugin.demo"), None));
    assert!(meta.matches_source(None, None));

    overlays.close_variants_popover();
    assert_eq!(overlays.popover, None);
    assert_eq!(overlays.popover_selection, None);

    overlays.popover = Some(PopoverKind::Speed);
    overlays.close_variants_popover();
    assert_eq!(overlays.popover, Some(PopoverKind::Speed));
}

#[test]
fn stacked_consent_sheets_and_modal_error_clear_do_not_clobber_active_state() {
    use iris_api::v2::Id;
    use std::collections::BTreeSet;

    // Stacked Origin (Id(2)) submitting while background Review (Id(1)) completes or is replaced.
    let mut consent_busy = BTreeSet::new();
    consent_busy.insert(Id(1));
    consent_busy.insert(Id(2));
    consent_busy.remove(&Id(1));
    assert!(consent_busy.contains(&Id(2)));

    // Once dispatch has matched a submission, only its owner can clear the busy state.
    let mut modal_state = iris_app::PluginModalState::default();
    let buf = TextInputBuffers::default();
    let modal = sample_plugin_modal();
    assert!(
        modal_state
            .begin_submit(1, buf.collect_modal_values("demo.src", &modal),)
            .is_some()
    );
    assert!(!modal_state.fail_submission_for(2, None));
    assert!(modal_state.is_submitting(1));
    assert!(modal_state.fail_submission_for(1, None));
    assert!(!modal_state.is_submitting(1));
}

#[test]
fn scrollbar_pointer_offset_and_hit_test_cover_bounds_and_round_trip() {
    use super::kit::list_row::{
        ThumbHit, scrollbar_geometry, scrollbar_offset_for_pointer, thumb_hit_test,
    };

    for bad in [
        scrollbar_offset_for_pointer(f32::NAN, 300., 900., 12.),
        scrollbar_offset_for_pointer(40., f32::INFINITY, 900., 12.),
        scrollbar_offset_for_pointer(40., 300., f32::NEG_INFINITY, 12.),
        scrollbar_offset_for_pointer(40., 300., 900., f32::NAN),
        scrollbar_offset_for_pointer(40., 0., 900., 12.),
        scrollbar_offset_for_pointer(40., 20., 900., 12.),
        scrollbar_offset_for_pointer(40., 300., 1., 12.),
    ] {
        assert_eq!(bad, 0.);
    }
    assert!(thumb_hit_test(f32::NAN, 300., 900., 0.).is_none());
    assert!(thumb_hit_test(10., 20., 900., 0.).is_none());
    assert!(thumb_hit_test(10., 300., 0.5, 0.).is_none());

    // Round-trip: dragging from the thumb's painted top + grab_offset recovers the same scroll offset.
    let (view_h, max_y) = (240.0_f32, 960.0_f32);
    for sample_offset in [0.0_f32, -120., -480., -840., -960.] {
        let (top, thumb_h) = scrollbar_geometry(view_h, max_y, sample_offset).unwrap();
        let grab = thumb_h * 0.35;
        match thumb_hit_test(top + grab, view_h, max_y, sample_offset) {
            Some(ThumbHit::OnThumb { grab_offset }) => {
                assert!(
                    (grab_offset - grab).abs() < 1e-4,
                    "grab={grab} grab_offset={grab_offset}"
                );
            }
            other => panic!("expected OnThumb for offset={sample_offset}, got {other:?}"),
        }
        let recovered = scrollbar_offset_for_pointer(top + grab, view_h, max_y, grab);
        assert!(
            (recovered - sample_offset).abs() < 1e-3,
            "offset={sample_offset} recovered={recovered}"
        );
    }

    // Clicking outside the thumb jumps cleanly and clamps at both ends of the track.
    let expected_half_thumb = scrollbar_geometry(view_h, max_y, -480.).unwrap().1 * 0.5;
    match thumb_hit_test(-50., view_h, max_y, -480.) {
        Some(ThumbHit::TrackJump {
            grab_offset,
            new_offset,
        }) => {
            assert!((grab_offset - expected_half_thumb).abs() < 1e-4);
            assert_eq!(new_offset, 0.);
        }
        other => panic!("expected top TrackJump, got {other:?}"),
    }
    match thumb_hit_test(view_h + 50., view_h, max_y, 0.) {
        Some(ThumbHit::TrackJump {
            grab_offset,
            new_offset,
        }) => {
            assert!((grab_offset - expected_half_thumb).abs() < 1e-4);
            assert_eq!(new_offset, -max_y);
        }
        other => panic!("expected bottom TrackJump, got {other:?}"),
    }
}

#[test]
fn list_cursor_skips_dividers_and_plugin_headers_in_both_directions() {
    use super::nav::ListCursor;

    // Layout: [Divider, Item(1), Divider, Header, Item(4), Item(5), Divider, Header, Item(8), Divider]
    let selectable = [
        false, true, false, false, true, true, false, false, true, false,
    ];
    let len = selectable.len();

    assert_eq!(
        ListCursor::skip_non_selectable(None, 1, len, |i| selectable[i]),
        Some(1)
    );
    assert_eq!(
        ListCursor::skip_non_selectable(None, -1, len, |i| selectable[i]),
        Some(8)
    );
    assert_eq!(
        ListCursor::skip_non_selectable(Some(1), 1, len, |i| selectable[i]),
        Some(4)
    );
    assert_eq!(
        ListCursor::skip_non_selectable(Some(4), 1, len, |i| selectable[i]),
        Some(5)
    );
    assert_eq!(
        ListCursor::skip_non_selectable(Some(5), 1, len, |i| selectable[i]),
        Some(8)
    );
    assert_eq!(
        ListCursor::skip_non_selectable(Some(8), 1, len, |i| selectable[i]),
        Some(1)
    );
    assert_eq!(
        ListCursor::skip_non_selectable(Some(1), -1, len, |i| selectable[i]),
        Some(8)
    );
    assert_eq!(
        ListCursor::skip_non_selectable(Some(4), -1, len, |i| selectable[i]),
        Some(1)
    );
    assert_eq!(
        ListCursor::edge_selectable(false, len, |i| selectable[i]),
        Some(1)
    );
    assert_eq!(
        ListCursor::edge_selectable(true, len, |i| selectable[i]),
        Some(8)
    );

    // Degenerate cases: empty or all dividers/headers never panic or loop.
    assert_eq!(ListCursor::skip_non_selectable(None, 1, 0, |_| true), None);
    assert_eq!(
        ListCursor::skip_non_selectable(Some(0), 1, 4, |_| false),
        None
    );
    assert_eq!(ListCursor::edge_selectable(false, 3, |_| false), None);
    assert_eq!(ListCursor::clamp(Some(9), 4), Some(3));
    assert_eq!(ListCursor::clamp(Some(0), 0), None);
    assert_eq!(ListCursor::move_by(Some(0), -1, 3), Some(2));
    assert_eq!(ListCursor::move_by(Some(2), 1, 3), Some(0));
    assert_eq!(ListCursor::edge(false, 5), Some(0));
    assert_eq!(ListCursor::edge(true, 5), Some(4));
}

#[test]
fn root_nav_priority_settings_tabs_and_dir_search_enter_respect_five_layer_stack() {
    use super::nav::{
        RootNavLayer, RootNavSnapshot, directory_search_target, resolve_root_nav_layer,
    };
    use super::settings::{
        SETTINGS_TABS, matching_settings_entries, settings_tab_for_digit, step_settings_tab,
    };

    use super::state::OverlayStackSnapshot;

    // Layer 1 & Layer 2 always block #root navigation for non-trusted overlays.
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            recording_shortcut: true,
            overlays: OverlayStackSnapshot {
                settings_open: true,
                has_popover: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::Blocked
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            text_input_focused: true,
            overlays: OverlayStackSnapshot {
                settings_open: true,
                has_context_menu: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::Blocked
    );

    // Strict reverse Z-order: HostConsent > TrustedWorkbenchModal > WorkbenchEntryMenu >
    // FloatingPluginModal > BuiltinDialog > Palette > Settings > ContextMenu > AppMenu > Popover > Workspace.
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            recording_shortcut: true,
            text_input_focused: true,
            overlays: OverlayStackSnapshot {
                has_host_consent: true,
                has_trusted_workbench_modal: true,
                has_floating_plugin_modal: true,
                settings_open: true,
                ..Default::default()
            },
        }),
        RootNavLayer::HostConsent
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            text_input_focused: true,
            overlays: OverlayStackSnapshot {
                has_trusted_workbench_modal: true,
                has_workbench_entry_menu: true,
                has_floating_plugin_modal: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::TrustedWorkbenchModal
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            text_input_focused: true,
            overlays: OverlayStackSnapshot {
                has_workbench_entry_menu: true,
                has_floating_plugin_modal: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::WorkbenchEntryMenu
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_floating_plugin_modal: true,
                has_builtin_dialog: true,
                settings_open: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::PluginModal
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_builtin_dialog: true,
                settings_open: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::BuiltinDialog
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                palette_open: true,
                settings_open: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::Palette
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                settings_open: true,
                has_context_menu: true,
                has_app_menu: true,
                has_popover: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::Settings
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_context_menu: true,
                has_app_menu: true,
                has_popover: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::ContextMenu
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_app_menu: true,
                has_popover: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::AppMenu
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_popover: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::Popover
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot::default()),
        RootNavLayer::Workspace
    );

    // Settings tab Alt+1..=7 and '[' / ']' stepping cover all 7 tabs cleanly.
    assert_eq!(SETTINGS_TABS.len(), 7);
    for (idx, &expected) in SETTINGS_TABS.iter().enumerate() {
        let key = (idx + 1).to_string();
        assert_eq!(settings_tab_for_digit(&key), Some(expected));
    }
    assert_eq!(settings_tab_for_digit("0"), None);
    assert_eq!(settings_tab_for_digit("8"), None);
    assert_eq!(
        step_settings_tab(SettingsTab::General, -1),
        SettingsTab::About
    );
    assert_eq!(
        step_settings_tab(SettingsTab::About, 1),
        SettingsTab::General
    );
    assert!(matching_settings_entries(iris_core::locale::UiLocale::ZhHans, "   ").is_empty());
    assert!(
        matching_settings_entries(iris_core::locale::UiLocale::ZhHans, "字幕")
            .iter()
            .any(|(tab, _, _)| *tab == SettingsTab::Tracks)
    );
    assert!(
        matching_settings_entries(iris_core::locale::UiLocale::ZhHans, "快捷键 录制")
            .iter()
            .any(|(tab, _, _)| *tab == SettingsTab::Shortcuts)
    );

    // Files sidebar search Enter decision: explicit cursor wins, else remote search, else local first row.
    assert_eq!(directory_search_target(Some(2), 5, "ep", true), Some(2));
    assert_eq!(directory_search_target(Some(9), 3, "ep", false), Some(2));
    assert_eq!(directory_search_target(None, 5, "ep", true), None);
    assert_eq!(directory_search_target(None, 5, "ep", false), Some(0));
    assert_eq!(directory_search_target(None, 5, "   ", false), None);
    assert_eq!(directory_search_target(Some(0), 0, "ep", false), None);

    // Overlay cursor fields reset cleanly on menu/overlay transitions & Esc dismissal.
    // Pressing Esc inside Settings -> Plugins detail leaves the detail page first before closing Settings.
    let mut ov = OverlayState {
        popover: Some(PopoverKind::Subtitles),
        popover_selection: Some(PopoverSelection {
            generation: 0,
            label: "selection".into(),
            action: super::popover::PopoverAction::SelectSubtitle(2),
        }),
        context_menu: Some(ContextMenu {
            child: None,
            pos: Point::new(px(12.), px(12.)),
            target: ContextTarget::Viewport,
        }),
        context_menu_selection: Some(gpui::ElementId::from("selected")),
        settings_open: true,
        settings_tab: SettingsTab::Plugins,
        plugin_detail: Some("community.bilibili".into()),
        settings_search_index: Some(1),
        settings_tab_kb_focused: true,
        ..Default::default()
    };
    let mut buf = TextInputBuffers::default();
    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::LeavePluginDetail
    );
    assert!(ov.settings_open);
    assert_eq!(ov.plugin_detail, None);
    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::CloseSettings
    );
    assert!(!ov.settings_open);
    assert_eq!(ov.settings_search_index, None);
    assert!(!ov.settings_tab_kb_focused);
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, false),
        EscapeStep::CloseContextMenu
    );
    assert_eq!(ov.context_menu_selection, None);
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, false),
        EscapeStep::ClosePopover
    );
    assert_eq!(ov.popover_selection, None);
}

#[test]
fn chinese_ime_marked_range_blocks_text_field_nav_interception() {
    use super::nav::should_intercept_text_field_nav;

    let mut input = TextInputState::default();
    input.replace_and_mark_utf16(None, "zimu", None);
    assert!(input.marked_range.is_some());

    // During active Chinese IME composition, Up/Down/Enter must NEVER be stolen by list navigation.
    for key in ["up", "down", "enter"] {
        assert!(!should_intercept_text_field_nav(
            input.marked_range.is_some(),
            false,
            false,
            false,
            key,
        ));
    }

    // Once the IME commits the candidate text, marked_range clears and list navigation resumes.
    input.replace_utf16(None, "字幕");
    assert!(input.marked_range.is_none());
    for key in ["up", "down", "enter"] {
        assert!(should_intercept_text_field_nav(
            input.marked_range.is_some(),
            false,
            false,
            false,
            key,
        ));
        assert!(!should_intercept_text_field_nav(
            false, true, false, false, key
        ));
        assert!(!should_intercept_text_field_nav(
            false, false, true, false, key
        ));
        assert!(!should_intercept_text_field_nav(
            false, false, false, true, key
        ));
    }
    for non_nav in ["left", "right", "home", "end", "a", "escape"] {
        assert!(!should_intercept_text_field_nav(
            false, false, false, false, non_nav
        ));
    }
}

#[test]
fn dock_separator_collapsing_strips_leading_trailing_adjacent_and_spacer_edges() {
    use super::controls::{DockToken, collapse_dock_tokens};

    let raw = vec![
        DockToken::Separator,
        DockToken::Separator,
        DockToken::Item("play"),
        DockToken::Separator,
        DockToken::Separator,
        DockToken::Item("loop"),
        DockToken::Separator,
        DockToken::Spacer,
        DockToken::Separator,
        DockToken::Item("vol"),
        DockToken::Separator,
        DockToken::Item("more"),
        DockToken::Separator,
        DockToken::Separator,
    ];
    assert_eq!(
        collapse_dock_tokens(raw),
        vec![
            DockToken::Item("play"),
            DockToken::Separator,
            DockToken::Item("loop"),
            DockToken::Spacer,
            DockToken::Item("vol"),
            DockToken::Separator,
            DockToken::Item("more"),
        ]
    );
    assert!(
        collapse_dock_tokens::<&str>(vec![DockToken::Separator, DockToken::Separator]).is_empty()
    );
}

#[test]
fn dock_visibility_and_more_menu_overflow_cover_all_controls_without_gaps_or_duplicates() {
    use iris_core::library::Kind;
    use iris_core::settings::{DockStyle, UiSize};

    use super::controls::{DockOverflowControl, DockSlotOccupancy, DockVisibility};
    use super::plugin_ui::MAX_VISIBLE_STATUS_BADGES;

    assert_eq!(MAX_VISIBLE_STATUS_BADGES, 2);
    let visible_toolbar_count_for_width = |toolbar_buttons, width| {
        DockVisibility::for_width_with_slots(
            width,
            Kind::Video,
            DockStyle::Standard,
            DockSlotOccupancy {
                toolbar_buttons,
                ..DockSlotOccupancy::WORST_CASE
            },
        )
        .toolbar_inline
        .unwrap_or_default()
    };
    assert_eq!(visible_toolbar_count_for_width(0, 1760.), 0);
    assert_eq!(visible_toolbar_count_for_width(3, 1440.), 3);
    for (width, expected) in [(960., 2), (1120., 4), (1440., 8), (1760., 12)] {
        assert_eq!(visible_toolbar_count_for_width(15, width), expected);
    }
    for (size, expected) in [
        (UiSize::Small, 8),
        (UiSize::Standard, 4),
        (UiSize::Large, 4),
        (UiSize::XLarge, 2),
    ] {
        assert_eq!(
            visible_toolbar_count_for_width(12, 1440. / size.layout_scale()),
            expected
        );
    }

    let expected_video = [
        DockOverflowControl::Subtitles,
        DockOverflowControl::AudioTrack,
        DockOverflowControl::Speed,
        DockOverflowControl::StreamVariant,
        DockOverflowControl::Volume,
        DockOverflowControl::Loop,
        DockOverflowControl::Favorite,
        DockOverflowControl::MediaInfo,
        DockOverflowControl::PluginToolbar,
        DockOverflowControl::PluginStatus,
    ];
    let expected_audio = [
        DockOverflowControl::Subtitles,
        DockOverflowControl::AudioTrack,
        DockOverflowControl::Speed,
        DockOverflowControl::StreamVariant,
        DockOverflowControl::Volume,
        DockOverflowControl::Loop,
        DockOverflowControl::Favorite,
        DockOverflowControl::MediaInfo,
        DockOverflowControl::PluginToolbar,
        DockOverflowControl::PluginStatus,
    ];
    let expected_photo = [
        DockOverflowControl::PhotoZoom,
        DockOverflowControl::PhotoFit,
        DockOverflowControl::PhotoActualSize,
        DockOverflowControl::PhotoRotateCw,
        DockOverflowControl::PhotoFlipH,
        DockOverflowControl::PhotoFilmstrip,
        DockOverflowControl::Favorite,
        DockOverflowControl::MediaInfo,
        DockOverflowControl::PluginToolbar,
        DockOverflowControl::PluginStatus,
    ];

    for width in [480.0_f32, 600.0, 960.0, 1440.0] {
        for style in [DockStyle::Standard, DockStyle::Floating] {
            for (kind, expected) in [
                (Kind::Video, expected_video.as_slice()),
                (Kind::Audio, expected_audio.as_slice()),
                (Kind::Photo, expected_photo.as_slice()),
            ] {
                let vis = DockVisibility::for_width(width, kind, style);
                let visible = vis.visible_secondary_controls(kind);
                let overflow = vis.overflow_controls(kind);

                // Strictly disjoint and complete: every control is either on the dock OR in MoreMenu.
                for ctrl in &visible {
                    assert!(
                        !overflow.contains(ctrl),
                        "{ctrl:?} duplicated at w={width}, kind={kind:?}, style={style:?}"
                    );
                }
                assert_eq!(
                    visible.len() + overflow.len(),
                    expected.len(),
                    "control count mismatch at w={width}, kind={kind:?}, style={style:?}"
                );
                for ctrl in expected {
                    assert!(
                        visible.contains(ctrl) || overflow.contains(ctrl),
                        "{ctrl:?} unreachable at w={width}, kind={kind:?}, style={style:?}"
                    );
                }

                if width <= 480.0 {
                    assert!(
                        !overflow.is_empty(),
                        "narrow 480px window should overflow secondary controls for {kind:?}"
                    );
                }
                if width >= 1440.0 {
                    assert!(
                        overflow.is_empty(),
                        "wide 1440px window should keep all secondary controls visible for {kind:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn settings_form_visibility_search_badges_and_escape_cleanup_prevent_focus_deadlocks() {
    use iris_core::keymap::ActionCategory;
    use iris_core::locale::UiLocale;

    use super::settings::matching_settings_entries;
    use super::state::{AppearanceView, PluginsView, ShortcutFilter, TracksView};

    // 1. Per-tab & per-sub-view visibility validation prevents hidden settings:* inputs
    //    from holding form_focus across tab/sub-tab switches or active global search.
    let mut ov = OverlayState {
        settings_open: true,
        settings_tab: SettingsTab::Appearance,
        appearance_view: AppearanceView::ThemeFonts,
        tracks_view: TracksView::Subtitles,
        plugins_view: PluginsView::Discover,
        ..Default::default()
    };
    assert!(ov.is_settings_form_key_visible("settings:global-search", false));
    assert!(ov.is_settings_form_key_visible("settings:global-search", true));
    assert!(ov.is_settings_form_key_visible("settings:ui-font", false));
    assert!(ov.is_settings_form_key_visible("settings:mono-font", false));
    assert!(!ov.is_settings_form_key_visible("settings:ui-font", true));
    assert!(!ov.is_settings_form_key_visible("settings:sub-font", false));
    assert!(!ov.is_settings_form_key_visible("settings:shortcut-filter", false));
    assert!(!ov.is_settings_form_key_visible("settings:plugin-dir-search", false));

    ov.appearance_view = AppearanceView::LayoutOverlays;
    assert!(!ov.is_settings_form_key_visible("settings:ui-font", false));
    assert!(!ov.is_settings_form_key_visible("settings:mono-font", false));

    ov.settings_tab = SettingsTab::Tracks;
    assert!(ov.is_settings_form_key_visible("settings:sub-font", false));
    ov.tracks_view = TracksView::Audio;
    assert!(!ov.is_settings_form_key_visible("settings:sub-font", false));

    ov.settings_tab = SettingsTab::Shortcuts;
    assert!(ov.is_settings_form_key_visible("settings:shortcut-filter", false));
    assert!(!ov.is_settings_form_key_visible("settings:shortcut-filter", true));

    ov.settings_tab = SettingsTab::Plugins;
    assert!(ov.is_settings_form_key_visible("settings:plugin-dir-search", false));
    ov.plugins_view = PluginsView::Installed;
    assert!(!ov.is_settings_form_key_visible("settings:plugin-dir-search", false));

    // 2. Esc clears non-empty global search (even when blurred) BEFORE LeavePluginDetail
    //    or CloseSettings, and closing Settings clears transient filters and plugin_detail.
    let mut buf = TextInputBuffers::default();
    ov.settings_tab = SettingsTab::Plugins;
    ov.plugins_view = PluginsView::Installed;
    ov.plugin_detail = Some("community.bilibili".into());
    ov.shortcut_filter = ShortcutFilter::Category(ActionCategory::View);
    buf.form_fields.insert(
        "settings:global-search".into(),
        TextInputState::with_text("字幕"),
    );
    buf.form_fields.insert(
        "settings:shortcut-filter".into(),
        TextInputState::with_text("zoom"),
    );

    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::BlurSidebarForm
    );
    assert!(!buf.form_fields.contains_key("settings:global-search"));
    assert!(ov.settings_open && ov.plugin_detail.is_some());

    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::LeavePluginDetail
    );
    assert!(ov.settings_open && ov.plugin_detail.is_none());

    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::CloseSettings
    );
    assert!(!ov.settings_open);
    assert!(!buf.form_fields.contains_key("settings:shortcut-filter"));
    assert_eq!(ov.shortcut_filter, ShortcutFilter::All);

    // Focused non-empty global search clears text AND blurs active_form_key in one Esc step.
    ov.open_settings(Some(SettingsTab::General));
    buf.select_form("settings:global-search".into(), None);
    buf.form_fields.insert(
        "settings:global-search".into(),
        TextInputState::with_text("webp"),
    );
    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::BlurSidebarForm
    );
    assert!(buf.active_form_key().is_none());
    assert!(buf.form_fields["settings:global-search"].is_empty());
    assert_eq!(
        ov.dismiss_settings_escape(&mut buf),
        EscapeStep::CloseSettings
    );

    // 3. Global Settings Search shows `Tab › Sub-tab` badges, includes new keywords
    //    (volume/200, png/jpeg/webp), routes Startup Window State to General -> Basic,
    //    and excludes deleted live toggles.
    let vol_hits = matching_settings_entries(UiLocale::En, "volume 200");
    assert!(
        vol_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::Tracks
                && badge == "Subtitles & Audio › Audio"),
        "expected volume 200 hit in Subtitles & Audio › Audio: {vol_hits:?}"
    );
    let shot_hits = matching_settings_entries(UiLocale::En, "webp");
    assert!(
        shot_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::Playback && badge == "Playback › Video"),
        "expected webp hit in Playback › Video: {shot_hits:?}"
    );
    let startup_hits = matching_settings_entries(UiLocale::En, "startup");
    assert!(
        startup_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::General && badge == "General › Basic"),
        "expected startup hit in General › Basic: {startup_hits:?}"
    );
    let about_hits = matching_settings_entries(UiLocale::En, "iris-plugins");
    assert!(
        about_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::About && badge == "About"),
        "expected iris-plugins hit in About: {about_hits:?}"
    );
    let update_hits = matching_settings_entries(UiLocale::En, "update");
    assert!(
        update_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::About && badge == "About"),
        "expected update hit in About: {update_hits:?}"
    );
    assert!(matching_settings_entries(UiLocale::En, "always on top").is_empty());
}

#[test]
fn dock_visibility_scaling_floating_status_and_filmstrip_window_bounds() {
    use iris_core::library::Kind;
    use iris_core::settings::DockStyle;

    use super::controls::{DockOverflowControl, DockVisibility, FLOATING_DOCK_MAX_W};
    use super::viewport_cards::photo_filmstrip_window_len;

    // High ui_scale shrinks effective dock width so secondary controls overflow before clipping.
    let unscaled = DockVisibility::for_scaled_width(720., 1.0, Kind::Video, DockStyle::Standard);
    let scaled = DockVisibility::for_scaled_width(
        720.,
        iris_core::settings::UiSize::XLarge.layout_scale(),
        Kind::Video,
        DockStyle::Standard,
    );
    assert!(unscaled.show_volume_bars && unscaled.show_speed);
    assert!(!scaled.show_volume_bars && !scaled.show_speed);
    assert!(
        scaled
            .overflow_controls(Kind::Video)
            .contains(&DockOverflowControl::StreamVariant)
    );
    assert!(
        scaled
            .overflow_controls(Kind::Video)
            .contains(&DockOverflowControl::PluginToolbar)
    );

    // Floating dock capsule shows plugin UiStatus badges and normal (non-compact) spacing/readout
    // across all media kinds at max width (760px >= 680px), staying compact below 680px.
    for kind in [Kind::Video, Kind::Audio, Kind::Photo] {
        let floating =
            DockVisibility::for_scaled_width(FLOATING_DOCK_MAX_W, 1.0, kind, DockStyle::Floating);
        assert!(
            floating.status_inline.is_some(),
            "Floating dock at FLOATING_DOCK_MAX_W should show UiStatus for {kind:?}"
        );
        assert!(
            !floating.compact,
            "Floating dock at 760px should use normal spacing/readout for {kind:?}"
        );
        let narrow_floating =
            DockVisibility::for_scaled_width(640., 1.0, kind, DockStyle::Floating);
        assert!(narrow_floating.compact);
    }

    // Shrink below three cards only when there is no room for the 186 px frame.
    assert_eq!(photo_filmstrip_window_len(f32::NAN), 0);
    assert_eq!(photo_filmstrip_window_len(65.), 0);
    assert_eq!(photo_filmstrip_window_len(120.), 1);
    assert_eq!(photo_filmstrip_window_len(185.), 2);
    for width in 0..=960 {
        let count = photo_filmstrip_window_len(width as f32);
        assert!(count <= 11 && (count == 0 || count * 60 + 6 <= width));
    }
    assert_eq!(photo_filmstrip_window_len(200.), 3);
    assert_eq!(photo_filmstrip_window_len(480.), 7);
    assert_eq!(photo_filmstrip_window_len(666.), 10);
    assert_eq!(photo_filmstrip_window_len(900.), 11);
    assert_eq!(photo_filmstrip_window_len(1920.), 11);
}

#[test]
fn app_menu_state_is_mutually_exclusive_with_menus_and_modals_and_dismisses_on_escape() {
    let mut overlay = OverlayState::default();
    let mut buffers = TextInputBuffers::default();

    overlay.open_app_menu();
    assert!(overlay.app_menu.is_some());
    assert!(overlay.has_menu_or_modal());

    // Opening a popover closes AppMenu automatically.
    overlay.toggle_popover(PopoverKind::Speed);
    assert!(overlay.app_menu.is_none());
    assert_eq!(overlay.popover, Some(PopoverKind::Speed));

    // Re-opening AppMenu closes the popover.
    overlay.open_app_menu();
    assert!(overlay.app_menu.is_some());
    assert_eq!(overlay.popover, None);

    // Context menu supersedes AppMenu cleanly.
    overlay.open_context_menu(ContextMenu {
        child: None,
        target: ContextTarget::Viewport,
        pos: Point::new(px(12.), px(24.)),
    });
    assert!(overlay.app_menu.is_none());
    assert!(overlay.context_menu.is_some());

    // Opening palette or settings closes AppMenu via close_all().
    overlay.open_app_menu();
    assert!(overlay.toggle_palette());
    assert!(overlay.app_menu.is_none());
    overlay.open_app_menu();
    overlay.open_settings(Some(SettingsTab::General));
    assert!(overlay.app_menu.is_none());

    // The player menu preserves Settings but supersedes a player dialog.
    overlay.open_app_menu();
    assert!(overlay.app_menu.is_some());
    assert!(overlay.settings_open);
    overlay.open_dialog(BuiltinDialog::OpenUrl);
    assert!(overlay.app_menu.is_none());
    assert!(overlay.dialog.is_some());
    overlay.open_app_menu();
    assert!(overlay.app_menu.is_some());
    assert!(overlay.dialog.is_none());
    overlay.close_app_menu();

    // Esc peels AppMenu before Popover/MediaInfo and after ContextMenu.
    overlay.open_app_menu();
    overlay.info_open = true;
    assert_eq!(
        overlay.dismiss_next_escape(&mut buffers, PluginFormLayer::None, false, false),
        EscapeStep::CloseAppMenu
    );
    assert!(overlay.app_menu.is_none());
    assert!(overlay.info_open);
    assert_eq!(
        overlay.dismiss_next_escape(&mut buffers, PluginFormLayer::None, false, false),
        EscapeStep::CloseInfo
    );
}

#[test]
fn settings_font_drafts_follow_peer_changes_without_overwriting_unapplied_text() {
    use super::state::settings_keys::{self, MONO_FONT, SUB_FONT, UI_FONT};
    use iris_app::WorkbenchController;
    use iris_core::settings::Settings;

    let mut local = WorkbenchController::new(Settings::default(), Default::default());
    let mut buffers = TextInputBuffers::default();
    for key in [UI_FONT, MONO_FONT, SUB_FONT] {
        buffers
            .form_fields
            .insert(key.into(), TextInputState::default());
    }
    buffers.select_form(MONO_FONT.into(), None);
    let mut sync = |buffers: &mut TextInputBuffers, ui: &str, mono: &str| {
        let peer = WorkbenchController::new(
            Settings {
                ui_font: ui.into(),
                mono_font: mono.into(),
                sub_font: ui.into(),
                ..Default::default()
            },
            Default::default(),
        );
        let snap = peer.export_sync_snapshot();
        let clean = settings_keys::clean_font_fields(buffers, local.settings());
        local.apply_sync_snapshot(&snap);
        settings_keys::sync_font_fields(buffers, local.settings(), clean);
        assert_eq!(
            buffers.form_fields[MONO_FONT].text(),
            local.settings().mono_font
        );
    };

    sync(&mut buffers, "Inter", "Menlo");
    assert_eq!(buffers.form_fields[UI_FONT].text(), "Inter");
    assert_eq!(buffers.form_fields[SUB_FONT].text(), "Inter");
    assert_eq!(buffers.active_form_key(), Some(MONO_FONT));
    buffers
        .form_fields
        .get_mut(MONO_FONT)
        .unwrap()
        .selected_range = 1..4;
    let layout = buffers.active_layout.clone();
    sync(&mut buffers, "Inter", "Menlo");
    assert_eq!(buffers.form_fields[MONO_FONT].selected_range, 1..4);
    assert!(std::rc::Rc::ptr_eq(&buffers.active_layout, &layout));
    buffers
        .form_fields
        .insert(UI_FONT.into(), TextInputState::with_text("Draft"));
    buffers.form_fields.get_mut(SUB_FONT).unwrap().marked_range = Some(0..5);
    sync(&mut buffers, "Arial", "Monaco");
    assert!(!std::rc::Rc::ptr_eq(&buffers.active_layout, &layout));
    assert_eq!(buffers.form_fields[SUB_FONT].text(), "Inter");
    assert_eq!(buffers.form_fields[SUB_FONT].marked_range, Some(0..5));
    sync(&mut buffers, "Arial", "Menlo");
    assert_eq!(buffers.form_fields[UI_FONT].text(), "Draft");
    // Applying both visible fields must not write an older peer value back.
    let _ = local.set_ui_font(buffers.form_fields[UI_FONT].text());
    let _ = local.set_mono_font(buffers.form_fields[MONO_FONT].text());
    assert_eq!(local.settings().ui_font, "Draft");
    assert_eq!(local.settings().mono_font, "Menlo");
}

#[test]
fn settings_font_drafts_follow_only_the_subtitle_value_changed_by_a_preset() {
    use super::state::settings_keys::{self, MONO_FONT, SUB_FONT, UI_FONT};
    use iris_core::settings::Settings;

    let mut buffers = TextInputBuffers::default();
    buffers
        .form_fields
        .insert(UI_FONT.into(), TextInputState::with_text("Draft"));
    buffers
        .form_fields
        .insert(SUB_FONT.into(), TextInputState::default());
    let mut settings = Settings::default();
    let clean = settings_keys::clean_font_fields(&buffers, &settings);
    settings.sub_font = "Noto Sans".into();
    settings_keys::sync_font_fields(&mut buffers, &settings, clean);
    assert_eq!(buffers.form_fields[SUB_FONT].text(), "Noto Sans");
    assert_eq!(buffers.form_fields[UI_FONT].text(), "Draft");
    assert!(!buffers.form_fields.contains_key(MONO_FONT));
}

#[test]
fn settings_font_drafts_survive_import_without_settings() {
    use super::state::settings_keys::{FONT_DRAFTS, UI_FONT};

    let mut overlays = OverlayState::default();
    let mut buffers = TextInputBuffers::default();
    for key in FONT_DRAFTS {
        buffers
            .form_fields
            .insert((*key).into(), TextInputState::with_text("Draft"));
    }
    buffers.select_form(UI_FONT.into(), None);
    overlays.finish_profile_import(&mut buffers, false);
    assert_eq!(buffers.active_form_key(), Some(UI_FONT));
    for key in FONT_DRAFTS {
        assert_eq!(buffers.form_fields[*key].text(), "Draft");
    }
    overlays.finish_profile_import(&mut buffers, true);
    assert!(buffers.active_form_key().is_none());
    assert!(buffers.form_fields.is_empty());
}

#[test]
fn settings_keys_clear_helpers_preserve_non_settings_and_font_draft_boundaries() {
    use super::state::settings_keys;

    let mut buffers = TextInputBuffers::default();
    for key in [
        settings_keys::GLOBAL_SEARCH,
        settings_keys::SHORTCUT_FILTER,
        settings_keys::PLUGIN_DIR_SEARCH,
        settings_keys::UI_FONT,
        settings_keys::MONO_FONT,
        settings_keys::SUB_FONT,
        "sb:plugin:filter",
    ] {
        buffers
            .form_fields
            .insert(key.to_string(), TextInputState::with_text("value"));
    }

    settings_keys::clear_transient(&mut buffers);
    for key in settings_keys::TRANSIENT {
        assert!(!buffers.form_fields.contains_key(*key));
    }
    for key in settings_keys::FONT_DRAFTS {
        assert!(buffers.form_fields.contains_key(*key));
    }
    assert!(buffers.form_fields.contains_key("sb:plugin:filter"));

    settings_keys::clear_font_drafts(&mut buffers);
    for key in settings_keys::FONT_DRAFTS {
        assert!(!buffers.form_fields.contains_key(*key));
    }
    assert!(buffers.form_fields.contains_key("sb:plugin:filter"));

    buffers.form_fields.insert(
        settings_keys::GLOBAL_SEARCH.to_string(),
        TextInputState::with_text("query"),
    );
    buffers.form_fields.insert(
        settings_keys::UI_FONT.to_string(),
        TextInputState::with_text("Inter"),
    );
    settings_keys::clear_all(&mut buffers);
    assert!(
        !buffers
            .form_fields
            .keys()
            .any(|k| k.starts_with(settings_keys::PREFIX))
    );
    assert!(buffers.form_fields.contains_key("sb:plugin:filter"));
}

#[test]
fn dock_slot_reclamation_popover_clamping_and_sidebar_nav_firewall_hold_under_scaled_ui() {
    use gpui::{Action, KeyContext};
    use iris_core::keymap::{Keymap, KeymapScheme};
    use iris_core::library::Kind;
    use iris_core::settings::DockStyle;

    use super::actions::{
        CycleWindowSize, ExitFullscreen, OpenCommandPalette, OpenFile, RotateCw, SeekForwardExact,
        SpeedDown, ToggleDirectory, ToggleFullscreen, ToggleMute, TogglePause, ToggleSearch,
        ToggleSubs, VolumeUp, runtime_bindings,
    };
    use super::build_root_key_context;
    use super::controls::{DockSlotOccupancy, DockVisibility};
    use super::popover::clamp_popover_left;
    use super::viewport::build_viewport_key_context_with_sidebar_nav;

    // 1. Reclaimed dock width has zero hidden slack, never gives Photo stream-variant credit,
    //    never self-bootstraps plugin toolbar onto narrow docks, and at 135% UI scale + 744pt
    //    player width keeps Volume/Speed visible while `visible ⊕ overflow` stays disjoint.
    let empty_slots = DockSlotOccupancy {
        toolbar_buttons: 0,
        status_badges: 0,
        has_stream_variant: false,
    };
    let one_tb_slots = DockSlotOccupancy {
        toolbar_buttons: 1,
        ..empty_slots
    };
    let two_tb_slots = DockSlotOccupancy {
        toolbar_buttons: 2,
        ..empty_slots
    };
    let one_status_slots = DockSlotOccupancy {
        status_badges: 1,
        ..empty_slots
    };
    assert_eq!(empty_slots.reclaimed_width_for_kind(Kind::Video), 178.0);
    assert_eq!(
        empty_slots.reclaimed_width_for_kind(Kind::Video)
            - one_tb_slots.reclaimed_width_for_kind(Kind::Video),
        24.0
    );
    assert_eq!(
        empty_slots.reclaimed_width_for_kind(Kind::Video)
            - one_status_slots.reclaimed_width_for_kind(Kind::Video),
        32.0
    );
    assert_eq!(
        DockSlotOccupancy::WORST_CASE.reclaimed_width_for_kind(Kind::Video),
        0.0
    );
    assert!(
        one_tb_slots.reclaimed_width_for_kind(Kind::Video)
            < empty_slots.reclaimed_width_for_kind(Kind::Video)
    );
    assert!(
        two_tb_slots.reclaimed_width_for_kind(Kind::Video)
            < one_tb_slots.reclaimed_width_for_kind(Kind::Video)
    );
    assert_eq!(
        empty_slots.reclaimed_width_for_kind(Kind::Photo),
        DockSlotOccupancy {
            has_stream_variant: true,
            ..empty_slots
        }
        .reclaimed_width_for_kind(Kind::Photo)
    );
    let narrow_with_two_tb =
        DockVisibility::for_width_with_slots(536.0, Kind::Video, DockStyle::Standard, two_tb_slots);
    assert!(narrow_with_two_tb.toolbar_inline.is_none());

    let vis_reclaimed = DockVisibility::for_scaled_width_with_slots(
        744.0,
        1.35,
        Kind::Video,
        DockStyle::Standard,
        one_tb_slots,
    );
    assert!(vis_reclaimed.show_volume_bars);
    assert!(vis_reclaimed.show_speed);
    assert!(vis_reclaimed.show_audio_track);
    assert!(vis_reclaimed.show_subtitles);
    assert!(vis_reclaimed.toolbar_inline.is_none());
    let visible = vis_reclaimed.visible_secondary_controls(Kind::Video);
    let overflow = vis_reclaimed.overflow_controls(Kind::Video);
    assert_eq!(visible.len() + overflow.len(), 10);
    for ctrl in &visible {
        assert!(!overflow.contains(ctrl));
    }

    // 2. Anchored bottom-dock popovers clamp strictly inside the player pane on both right and left
    //    docked sidebars so they never bleed across the sidebar divider.
    // Right sidebar (`player_span = [0, 744]`), `⋯` anchor near right edge of dock (`x = 706`).
    let right_clamped = clamp_popover_left(1264.0, 373.0, 706.0, Some((0.0, 744.0)));
    assert!(right_clamped >= 8.0 && right_clamped + 373.0 <= 744.0 - 8.0 + 1e-3);
    // Left sidebar (`player_span = [520, 1264]`), anchor near left edge of player (`x = 550`).
    let left_clamped = clamp_popover_left(1264.0, 373.0, 550.0, Some((520.0, 1264.0)));
    assert!(left_clamped >= 528.0 - 1e-3 && left_clamped + 373.0 <= 1264.0 - 8.0 + 1e-3);

    // 3. `Tab` sidebar keyboard navigation (`[Workspace, Viewport media=video SidebarNav]`) suppresses
    //    only sidebar-nav reserved keys (`Enter`, `Up`/`Down`, `[`/`]`, etc.), while preserving
    //    playback/media `Viewport` shortcuts (`Space`, `Left`/`Right`, `m`, `v`, `r`, etc.) as well
    //    as `Tab` (`ToggleDirectory`), `Ctrl+P`, `Ctrl+F`, `Ctrl+O`, and `Esc`.
    let sidebar_nav_ctx = [
        build_root_key_context(false, false, false),
        build_viewport_key_context_with_sidebar_nav(
            false,
            false,
            true,
            false,
            Some(Kind::Video),
            false,
        ),
    ];
    crate::with_test_app(|cx| {
        for scheme in [KeymapScheme::IrisDefault, KeymapScheme::PotPlayer] {
            let mut km = Keymap::default();
            km.scheme = scheme;
            let bindings = runtime_bindings(&km, cx);
            let matches_ctx = |action: &dyn Action, ctx: &[KeyContext]| {
                bindings
                    .iter()
                    .filter(|b| action.partial_eq(b.action()))
                    .any(|b| b.predicate().is_none_or(|p| p.depth_of(ctx).is_some()))
            };
            assert!(matches_ctx(&TogglePause, &sidebar_nav_ctx));
            assert!(matches_ctx(
                &SeekForwardExact {
                    key: "right".into()
                },
                &sidebar_nav_ctx
            ));
            assert!(matches_ctx(&ToggleMute, &sidebar_nav_ctx));
            assert!(matches_ctx(&ToggleSubs, &sidebar_nav_ctx));
            assert!(matches_ctx(&RotateCw, &sidebar_nav_ctx));
            assert!(!matches_ctx(&VolumeUp, &sidebar_nav_ctx));
            if scheme == KeymapScheme::IrisDefault {
                assert!(!matches_ctx(&CycleWindowSize, &sidebar_nav_ctx));
                assert!(!matches_ctx(&SpeedDown, &sidebar_nav_ctx));
                assert!(matches_ctx(&ToggleDirectory, &sidebar_nav_ctx));
                assert!(matches_ctx(&ToggleFullscreen, &sidebar_nav_ctx));
            } else {
                // PotPlayer binds `Enter` to `ToggleFullscreen` and `F7` to `ToggleDirectory`.
                assert!(!matches_ctx(&ToggleFullscreen, &sidebar_nav_ctx));
                assert!(matches_ctx(&ToggleDirectory, &sidebar_nav_ctx));
            }
            assert!(matches_ctx(&OpenCommandPalette, &sidebar_nav_ctx));
            assert!(matches_ctx(&ToggleSearch, &sidebar_nav_ctx));
            assert!(matches_ctx(&OpenFile, &sidebar_nav_ctx));
            assert!(matches_ctx(&ExitFullscreen, &sidebar_nav_ctx));
        }
    });
}

#[test]
fn presets_bind_cycle_and_direct_shortcuts_search_index_and_repaint_predicate() {
    use gpui::{Action, KeyContext, Keystroke};
    use iris_app::PluginDomainChanges;
    use iris_core::keymap::Keymap;
    use iris_core::library::Kind;
    use iris_core::locale::UiLocale;
    use iris_plugin_host::DirtySlots;

    use super::actions::{ActivatePreset, CyclePreset, runtime_bindings};
    use super::build_root_key_context;
    use super::settings::matching_settings_entries;
    use super::state::{AppearanceView, PopoverKind, settings_keys};
    use super::viewport::build_viewport_key_context_with_sidebar_nav;
    use super::views::should_repaint_plugin_outcome;

    let mut km = Keymap::default();
    km.overrides.insert("preset:cinema".into(), "alt-1".into());
    km.overrides.insert("preset:compact".into(), "enter".into());
    let bindings = crate::with_test_app(|cx| runtime_bindings(&km, cx));

    let cycle_binding = bindings
        .iter()
        .find(|b| CyclePreset.partial_eq(b.action()))
        .expect("cycle_preset must be bound");
    assert_eq!(
        cycle_binding.match_keystrokes(&[Keystroke::parse("alt-w").unwrap()]),
        Some(false)
    );
    let direct_binding = bindings
        .iter()
        .find(|b| {
            ActivatePreset {
                id: "cinema".into(),
            }
            .partial_eq(b.action())
        })
        .expect("preset:cinema must bind ActivatePreset");
    assert_eq!(
        direct_binding.match_keystrokes(&[Keystroke::parse("alt-1").unwrap()]),
        Some(false)
    );
    let enter_preset_binding = bindings
        .iter()
        .find(|b| {
            ActivatePreset {
                id: "compact".into(),
            }
            .partial_eq(b.action())
        })
        .expect("preset:compact must bind ActivatePreset");

    let modal_ctx = [
        KeyContext::parse("Workspace").unwrap(),
        KeyContext::parse("Modal").unwrap(),
    ];
    let typing_ctx = [
        KeyContext::parse("Workspace").unwrap(),
        KeyContext::parse("TextInput").unwrap(),
    ];
    let sidebar_nav_ctx = [
        build_root_key_context(false, false, false),
        build_viewport_key_context_with_sidebar_nav(
            false,
            false,
            true,
            false,
            Some(Kind::Video),
            false,
        ),
    ];
    assert!(
        cycle_binding
            .predicate()
            .unwrap()
            .depth_of(&modal_ctx)
            .is_none()
    );
    assert!(
        cycle_binding
            .predicate()
            .unwrap()
            .depth_of(&typing_ctx)
            .is_none()
    );
    assert!(
        cycle_binding
            .predicate()
            .unwrap()
            .depth_of(&sidebar_nav_ctx)
            .is_some()
    );
    assert!(
        direct_binding
            .predicate()
            .unwrap()
            .depth_of(&modal_ctx)
            .is_none()
    );
    assert!(
        direct_binding
            .predicate()
            .unwrap()
            .depth_of(&typing_ctx)
            .is_none()
    );
    assert!(
        enter_preset_binding
            .predicate()
            .unwrap()
            .depth_of(&sidebar_nav_ctx)
            .is_none(),
        "preset shortcut bound to SidebarNav-reserved key must be suppressed during SidebarNav"
    );

    // Appearance -> Presets sub-tab hides ThemeFonts font inputs from form-focus visibility.
    let mut ov = OverlayState {
        settings_open: true,
        settings_tab: SettingsTab::Appearance,
        appearance_view: AppearanceView::Presets,
        ..Default::default()
    };
    assert!(!ov.is_settings_form_key_visible(settings_keys::UI_FONT, false));
    assert!(!ov.is_settings_form_key_visible(settings_keys::MONO_FONT, false));

    // PopoverKind::Presets is mutually exclusive with AppMenu/ContextMenu and
    // dismisses on Escape cleanly.
    ov.open_app_menu();
    assert!(ov.app_menu.is_some());
    ov.toggle_popover(PopoverKind::Presets);
    assert_eq!(ov.popover, Some(PopoverKind::Presets));
    assert!(ov.app_menu.is_none());
    assert!(ov.settings_open);
    let mut buffers = TextInputBuffers::default();
    assert_eq!(
        ov.dismiss_next_escape(&mut buffers, PluginFormLayer::None, false, false),
        EscapeStep::ClosePopover
    );
    assert!(ov.popover.is_none());

    // PopoverKind::PlaybackMode toggles cleanly, supersedes other overlays, and dismisses on Esc.
    ov.open_settings(Some(SettingsTab::Playback));
    assert!(ov.settings_open);
    ov.toggle_popover(PopoverKind::PlaybackMode);
    assert_eq!(ov.popover, Some(PopoverKind::PlaybackMode));
    assert!(ov.settings_open);
    assert_eq!(
        ov.dismiss_next_escape(&mut buffers, PluginFormLayer::None, false, false),
        EscapeStep::ClosePopover
    );
    assert!(ov.popover.is_none());
    ov.toggle_popover(PopoverKind::PlaybackMode);
    ov.toggle_popover(PopoverKind::PlaybackMode);
    assert!(ov.popover.is_none());
    ov.open_dialog_over_settings(BuiltinDialog::SavePreset {
        scope: iris_core::preset::PresetCaptureScope::default(),
    });
    assert!(ov.dialog.is_some());
    buffers.select_form("preset_name".into(), None);
    assert_eq!(
        ov.dismiss_settings_escape(&mut buffers),
        EscapeStep::CloseBuiltinDialog
    );
    assert!(ov.dialog.is_none());
    assert!(buffers.active_form_key().is_none());

    let zh_hits = matching_settings_entries(UiLocale::ZhHans, "预设");
    assert!(
        zh_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::Appearance && badge.contains("工作区预设")),
        "expected zh preset search hit: {zh_hits:?}"
    );
    let en_hits = matching_settings_entries(UiLocale::En, "preset");
    assert!(
        en_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::Appearance && badge.contains("Presets")),
        "expected en preset search hit: {en_hits:?}"
    );

    let empty = PluginDomainChanges::default();
    assert!(should_repaint_plugin_outcome(
        DirtySlots {
            preset: true,
            ..Default::default()
        },
        false,
        &empty,
        false,
        false,
    ));
    assert!(should_repaint_plugin_outcome(
        DirtySlots::default(),
        false,
        &PluginDomainChanges {
            presets_changed: true,
            ..Default::default()
        },
        false,
        false,
    ));
}

#[test]
fn privacy_mode_action_binding_search_and_sync_contracts() {
    use gpui::Action as _;
    use iris_core::keymap::Keymap;
    use iris_core::locale::UiLocale;

    use super::actions::{TogglePrivacyMode, runtime_bindings};
    use super::settings::matching_settings_entries;
    use super::state::SettingsTab;

    let keymap = Keymap::default();
    let bindings = crate::with_test_app(|cx| runtime_bindings(&keymap, cx));
    assert!(
        bindings
            .iter()
            .any(|b| TogglePrivacyMode.partial_eq(b.action())),
        "expected TogglePrivacyMode runtime keybinding"
    );

    let zh_hits = matching_settings_entries(UiLocale::ZhHans, "隐私");
    assert!(
        zh_hits
            .iter()
            .any(|(tab, _, _)| *tab == SettingsTab::General),
        "expected zh privacy search hit: {zh_hits:?}"
    );
    let en_hits = matching_settings_entries(UiLocale::En, "privacy");
    assert!(
        en_hits
            .iter()
            .any(|(tab, _, _)| *tab == SettingsTab::General),
        "expected en privacy search hit: {en_hits:?}"
    );
}

#[test]
fn inline_plugin_form_demotes_escape_below_overlays_and_does_not_claim_modal_nav_layer() {
    use super::nav::{RootNavLayer, RootNavSnapshot, resolve_root_nav_layer};
    use super::state::OverlayStackSnapshot;

    // 1. An inline sidebar form does NOT set `has_floating_plugin_modal`, so foreground
    //    overlays keep their own RootNavLayer priority.
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_floating_plugin_modal: false,
                settings_open: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::Settings
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_floating_plugin_modal: false,
                has_builtin_dialog: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::BuiltinDialog
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_floating_plugin_modal: false,
                has_context_menu: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::ContextMenu
    );
    assert_eq!(
        resolve_root_nav_layer(RootNavSnapshot {
            overlays: OverlayStackSnapshot {
                has_floating_plugin_modal: false,
                has_popover: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        RootNavLayer::Popover
    );

    // 2. Escape peeling with an active inline sidebar plugin form MUST dismiss foreground
    //    dialogs, palette, context menu, popover, and info BEFORE cancelling the
    //    inline form — and must cancel the inline form BEFORE dismissing a floating sidebar
    //    drawer (`dir_popup`) or exiting fullscreen.
    let mut ov = OverlayState::default();
    let mut buf = TextInputBuffers::default();
    buf.form_fields.insert(
        "modal:iris.webdav:webdav.add:url".into(),
        TextInputState::with_text("https://dav.example.com"),
    );
    ov.dialog = Some(BuiltinDialog::OpenUrl);
    ov.palette_open = true;
    ov.settings_open = true;
    ov.context_menu = Some(ContextMenu {
        child: None,
        pos: Point::new(px(12.), px(12.)),
        target: ContextTarget::Viewport,
    });
    ov.popover = Some(PopoverKind::More);
    ov.info_open = true;
    ov.dir_popup = DirectoryPopup::Manual;

    for expected in [
        EscapeStep::CloseBuiltinDialog,
        EscapeStep::ClosePalette,
        EscapeStep::CloseContextMenu,
        EscapeStep::ClosePopover,
    ] {
        assert_eq!(
            ov.dismiss_next_escape(&mut buf, PluginFormLayer::Inline, false, true),
            expected,
            "foreground overlay {expected:?} must dismiss before inline plugin form"
        );
        // Inline modal fields remain untouched while foreground overlays are peeled.
        assert!(
            buf.form_fields
                .contains_key("modal:iris.webdav:webdav.add:url")
        );
    }

    // Once foreground overlays are gone, Esc cancels the inline form before closing dir_popup,
    // leaving the passive Media Info inspector open across fullscreen exit (#319).
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::Inline, false, true),
        EscapeStep::CancelPluginModal
    );
    assert!(
        !buf.form_fields
            .contains_key("modal:iris.webdav:webdav.add:url")
    );
    // Next Esc closes the floating sidebar drawer, then exits fullscreen while keeping Media Info open.
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, true),
        EscapeStep::CloseDirPopup
    );
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, true),
        EscapeStep::ExitFullscreen
    );
    assert!(ov.info_open);
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, false),
        EscapeStep::CloseInfo
    );
    assert!(!ov.info_open);
}

#[test]
fn player_escape_preserves_detached_sidebar_input() {
    let mut overlays = OverlayState::default();
    let mut inputs = TextInputBuffers::default();
    let key = "sb:example.notebook:query";
    inputs.select_form(key.into(), None);
    let layer = PluginFormLayer::sidebar(&inputs, false);
    assert_eq!(
        overlays.dismiss_next_escape(&mut inputs, layer, false, true),
        EscapeStep::ExitFullscreen
    );
    assert_eq!(inputs.active_form_key(), Some(key));
}

#[test]
fn floating_sidebar_escape_peels_search_and_source_tab_dropdown_before_drawer_and_fullscreen() {
    let mut ov = OverlayState {
        dir_popup: DirectoryPopup::Manual,
        ..Default::default()
    };
    let mut buf = TextInputBuffers::default();
    buf.select_form("sb:demo.plugin:filter".into(), None);
    buf.search_open = true;
    buf.search_input = TextInputState::with_text("episode");
    let mut dropdown_open = true;

    let local = PluginFormLayer::sidebar(&buf, true);
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, local, dropdown_open, true),
        EscapeStep::BlurSidebarForm
    );
    assert!(ov.dir_popup.is_open() && buf.search_open && dropdown_open);

    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, dropdown_open, true),
        EscapeStep::ClearSearchText
    );
    assert!(ov.dir_popup.is_open() && buf.search_open && buf.search_input.is_empty());

    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, dropdown_open, true),
        EscapeStep::CloseSearch
    );
    assert!(ov.dir_popup.is_open() && !buf.search_open && dropdown_open);

    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, dropdown_open, true),
        EscapeStep::CloseSourceTabDropdown
    );
    dropdown_open = false;
    assert!(ov.dir_popup.is_open());

    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, dropdown_open, true),
        EscapeStep::CloseDirPopup
    );
    assert!(!ov.dir_popup.is_open());

    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, dropdown_open, true),
        EscapeStep::ExitFullscreen
    );
}

#[test]
fn video_preview_ui_state_evicts_caches_and_skips_slow_network_paths() {
    use std::path::Path;

    use iris_core::player::PreviewFrame;

    use super::state::{VideoPreviewUiState, preview_frame_to_render_image};

    let mut preview = VideoPreviewUiState::default();
    let local_video = PathBuf::from("/local/movies/clip.mp4");
    assert!(preview.needs_thumbnail(&local_video));
    assert!(!preview.needs_thumbnail(Path::new(r"\\nas\media\clip.mp4")));
    assert!(!preview.needs_thumbnail(Path::new(r"\\?\UNC\nas\media\clip.mp4")));

    let frame = Arc::new(PreviewFrame {
        width: 2,
        height: 1,
        stride: 8,
        bgra: vec![10, 20, 240, 255, 240, 20, 10, 255],
    });
    let img = preview_frame_to_render_image(frame).expect("valid 2x1 preview frame");
    preview.prepare_hover_request(&local_video, 5);
    preview.insert_hover_image(5, Arc::clone(&img));
    preview.insert_thumb_image(local_video.clone(), img);

    assert!(preview.cached_hover(&local_video, 5).is_some());
    assert!(preview.cached_thumbnail(&local_video).is_some());

    preview.clear_caches();
    assert!(preview.cached_hover(&local_video, 5).is_none());
    assert!(preview.cached_thumbnail(&local_video).is_none());

    preview.insert_thumb_image(local_video.clone(), dummy_img());
    assert!(preview.cached_thumbnail(&local_video).is_some());
    preview.shutdown();
    assert!(preview.cached_thumbnail(&local_video).is_none());
}

#[test]
fn dock_precision_controls_scale_cleanly_across_media_kinds_and_widths() {
    use iris_core::library::Kind;
    use iris_core::settings::DockStyle;

    use super::controls::{DockSlotOccupancy, DockVisibility, FLOATING_DOCK_MAX_W};

    let empty_slots = DockSlotOccupancy {
        toolbar_buttons: 0,
        status_badges: 0,
        has_stream_variant: false,
    };

    // 1. Default (`precision_controls = false`) never surfaces `-1f`/`+1f` or idle `A-B`.
    for width in [500.0_f32, FLOATING_DOCK_MAX_W, 1280.0] {
        for style in [DockStyle::Standard, DockStyle::Floating] {
            for kind in [Kind::Video, Kind::Audio, Kind::Photo] {
                let vis = DockVisibility::for_width_with_precision(
                    width,
                    kind,
                    style,
                    empty_slots,
                    false,
                );
                assert!(!vis.show_frame_step);
                assert!(!vis.show_idle_ab_loop);
            }
        }
    }

    // 2. Floating dock (`760px`) with idle plugin slots surfaces `-1f`, `+1f`, idle `A-B`,
    //    `Loop`, and `Favorite`, while overflowing `MediaInfo` cleanly into `More`.
    let floating_video = DockVisibility::for_width_with_precision(
        FLOATING_DOCK_MAX_W,
        Kind::Video,
        DockStyle::Floating,
        empty_slots,
        true,
    );
    assert!(floating_video.show_frame_step);
    assert!(floating_video.show_idle_ab_loop);
    assert!(floating_video.show_loop);
    assert!(floating_video.show_favorite);
    assert!(!floating_video.show_info);

    // 3. Wide Standard dock (`1280px`) keeps precision controls alongside worst-case slots & info.
    let wide_standard = DockVisibility::for_width_with_precision(
        1280.0,
        Kind::Video,
        DockStyle::Standard,
        DockSlotOccupancy::WORST_CASE,
        true,
    );
    assert!(wide_standard.show_frame_step);
    assert!(wide_standard.show_idle_ab_loop);
    assert!(wide_standard.show_info);
    assert!(wide_standard.status_inline.is_some());

    // 4. Narrow dock (`500px`) backs off both precision controls cleanly.
    let narrow_video = DockVisibility::for_width_with_precision(
        500.0,
        Kind::Video,
        DockStyle::Standard,
        empty_slots,
        true,
    );
    assert!(!narrow_video.show_frame_step);
    assert!(!narrow_video.show_idle_ab_loop);

    // 5. Audio exposes idle `A-B` (with `Loop`) without video frame-step; Photo exposes neither.
    let wide_audio = DockVisibility::for_width_with_precision(
        FLOATING_DOCK_MAX_W,
        Kind::Audio,
        DockStyle::Floating,
        empty_slots,
        true,
    );
    assert!(!wide_audio.show_frame_step);
    assert!(wide_audio.show_idle_ab_loop);
    assert!(wide_audio.show_loop);

    let wide_photo = DockVisibility::for_width_with_precision(
        1280.0,
        Kind::Photo,
        DockStyle::Standard,
        empty_slots,
        true,
    );
    assert!(!wide_photo.show_frame_step);
    assert!(!wide_photo.show_idle_ab_loop);
}

#[test]
fn hold_speed_boost_keymap_firewalls_scope_badge_and_settings_search_contracts() {
    use gpui::{Action as _, KeyContext, Keystroke};
    use iris_core::keymap::{Keymap, KeymapScheme, find_action};
    use iris_core::library::Kind;
    use iris_core::locale::UiLocale;

    use super::actions::{HoldSpeedBoost, runtime_bindings};
    use super::build_root_key_context;
    use super::settings::{matching_settings_entries, scope_short_label};
    use super::strings::actions::{action_search_keywords, action_title};
    use super::viewport::build_viewport_key_context;

    // 1. `hold_speed_boost` has no default binding in any of the 4 built-in schemes,
    //    and Shortcuts Settings still displays the Video/Audio scope badge via `scope_mask()`.
    let entry = find_action("hold_speed_boost").expect("hold_speed_boost catalog entry");
    assert_eq!(scope_short_label(entry, UiLocale::ZhHans), "视频/音频");
    assert_eq!(scope_short_label(entry, UiLocale::En), "Video/Audio");
    assert_eq!(action_title(UiLocale::ZhHans, entry.id), "按住临时倍速");
    assert_eq!(
        action_title(UiLocale::En, entry.id),
        "Hold for Temporary Speed"
    );
    assert!(!action_search_keywords(entry.id).is_empty());

    crate::with_test_app(|cx| {
        for &scheme in KeymapScheme::ALL {
            let mut km = Keymap::default();
            km.scheme = scheme;
            let bindings = runtime_bindings(&km, cx);
            assert!(
                !bindings
                    .iter()
                    .any(|b| b.action().as_any().is::<HoldSpeedBoost>()),
                "hold_speed_boost must be unbound by default in {scheme:?}"
            );
        }

        // 2. When rebound (e.g. `d`), `HoldSpeedBoost` matches ONLY unobstructed Video/Audio
        //    viewports and is blocked by Photo, empty viewport, Modal, TextInput, and Recorder.
        let mut custom = Keymap::default();
        custom
            .overrides
            .insert("hold_speed_boost".into(), "d".into());
        let bindings = runtime_bindings(&custom, cx);
        let boost_bindings: Vec<_> = bindings
            .iter()
            .filter(|b| HoldSpeedBoost { key: "d".into() }.partial_eq(b.action()))
            .collect();
        assert_eq!(boost_bindings.len(), 2, "expected video + audio bindings");
        let typed = Keystroke::parse("d").unwrap();
        assert!(
            boost_bindings
                .iter()
                .all(|b| b.match_keystrokes(std::slice::from_ref(&typed)) == Some(false))
        );

        let matches_ctx = |ctx: &[KeyContext]| {
            boost_bindings
                .iter()
                .any(|b| b.predicate().unwrap().depth_of(ctx).is_some())
        };
        for kind in [Some(Kind::Video), Some(Kind::Audio)] {
            let ok_ctx = [
                build_root_key_context(false, false, false),
                build_viewport_key_context(false, false, false, kind, false),
            ];
            assert!(matches_ctx(&ok_ctx), "should dispatch for {kind:?}");
        }
        for blocked_kind in [None, Some(Kind::Photo)] {
            let ctx = [
                build_root_key_context(false, false, false),
                build_viewport_key_context(false, false, false, blocked_kind, false),
            ];
            assert!(!matches_ctx(&ctx), "must not dispatch for {blocked_kind:?}");
        }
        for (recording, modal, typing) in [
            (true, true, false),
            (false, true, false),
            (false, false, true),
        ] {
            let ctx = [
                build_root_key_context(recording, modal, typing),
                build_viewport_key_context(modal, false, typing, Some(Kind::Video), false),
            ];
            assert!(
                !matches_ctx(&ctx),
                "firewall must block hold_speed_boost for ({recording}, {modal}, {typing})"
            );
        }
    });

    // 3. Global Settings Search finds the new hold-right speed boost controls in both locales.
    let zh_hits = matching_settings_entries(UiLocale::ZhHans, "长按 倍速");
    assert!(
        zh_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::Playback && badge == "播放 › 视频播放"),
        "expected zh hold-speed hit in Playback › Video: {zh_hits:?}"
    );
    let en_hits = matching_settings_entries(UiLocale::En, "hold right speed");
    assert!(
        en_hits
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::Playback && badge == "Playback › Video"),
        "expected en hold-speed hit in Playback › Video: {en_hits:?}"
    );
    let zh_simul = matching_settings_entries(UiLocale::ZhHans, "多窗口 同时播放");
    assert!(
        zh_simul
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::Playback && badge == "播放 › 视频播放"),
        "expected zh simultaneous playback hit in Playback › Video: {zh_simul:?}"
    );
    let en_simul = matching_settings_entries(UiLocale::En, "simultaneous playback");
    assert!(
        en_simul
            .iter()
            .any(|(tab, _, badge)| *tab == SettingsTab::Playback && badge == "Playback › Video"),
        "expected en simultaneous playback hit in Playback › Video: {en_simul:?}"
    );
}

#[test]
fn stats_hud_and_info_card_stay_mutually_exclusive_share_polling_and_bind_cleanly() {
    use gpui::Action;
    use iris_core::keymap::{Keymap, KeymapScheme};
    use iris_core::library::Kind;

    use super::actions::ToggleStatsHud;
    use super::build_root_key_context;
    use super::viewport::build_viewport_key_context;
    use super::views::should_repaint_playback;

    // 1. OverlayState keeps Info card and Stats HUD mutually exclusive, shares a single
    //    `stats_overlay_open()` polling predicate, clears cleanly on media leave, and peels on Esc.
    let mut ov = OverlayState::default();
    let mut buf = TextInputBuffers::default();
    assert!(!ov.stats_overlay_open());

    assert!(ov.toggle_stats_hud());
    assert!(ov.stats_hud_open);
    assert!(!ov.info_open);
    assert!(ov.stats_overlay_open());

    // Opening Info card closes Stats HUD cleanly.
    assert!(ov.toggle_info_card());
    assert!(ov.info_open);
    assert!(!ov.stats_hud_open);
    assert!(ov.stats_overlay_open());

    // Opening Stats HUD closes Info card cleanly.
    assert!(ov.toggle_stats_hud());
    assert!(ov.stats_hud_open);
    assert!(!ov.info_open);
    assert!(ov.stats_overlay_open());

    // Escape dismisses Stats HUD cleanly.
    assert_eq!(
        ov.dismiss_next_escape(&mut buf, PluginFormLayer::None, false, false),
        EscapeStep::CloseInfo
    );
    assert!(!ov.stats_hud_open);
    assert!(!ov.stats_overlay_open());

    // Leaving media (`close_stats_overlays`) hides whichever stats surface was active.
    assert!(ov.toggle_stats_hud());
    ov.close_stats_overlays();
    assert!(!ov.stats_hud_open);
    assert!(!ov.info_open);
    assert!(!ov.stats_overlay_open());

    // 2. Refreshing MediaStats triggers repaint even when dock/settings/popovers are hidden.
    assert!(should_repaint_playback(
        &iris_app::PlaybackDomainChanges::default(),
        false,
        true,
        false,
        false,
        false,
        false,
    ));

    // 3. `toggle_stats_hud` binds to `shift-i` in `Viewport` context across all 4 built-in
    //    schemes and respects modal/recording/typing firewalls.
    crate::with_test_app(|cx| {
        for &scheme in KeymapScheme::ALL {
            let mut km = Keymap::default();
            km.scheme = scheme;
            let bindings = super::actions::runtime_bindings(&km, cx);
            let hud_bindings: Vec<_> = bindings
                .iter()
                .filter(|b| ToggleStatsHud.partial_eq(b.action()))
                .collect();
            assert_eq!(
                hud_bindings.len(),
                1,
                "expected single runtime binding for toggle_stats_hud in {scheme:?}"
            );
            let pred = hud_bindings[0].predicate().expect("Viewport predicate");
            for kind in [Some(Kind::Video), Some(Kind::Audio), Some(Kind::Photo)] {
                let active_ctx = [
                    build_root_key_context(false, false, false),
                    build_viewport_key_context(false, false, false, kind, false),
                ];
                assert!(
                    pred.depth_of(&active_ctx).is_some(),
                    "toggle_stats_hud should match in {scheme:?} for {kind:?}"
                );
            }
            for (recording, modal, typing) in [
                (true, true, false),
                (false, true, false),
                (false, false, true),
            ] {
                let blocked_ctx = [
                    build_root_key_context(recording, modal, typing),
                    build_viewport_key_context(modal, false, typing, Some(Kind::Video), false),
                ];
                assert!(
                    pred.depth_of(&blocked_ctx).is_none(),
                    "toggle_stats_hud must be blocked during ({recording}, {modal}, {typing})"
                );
            }
        }
    });
}

#[test]
fn drop_overlay_label_tracks_window_routing_and_never_claims_new_window() {
    use iris_app::WindowOccupancy;
    use iris_core::locale::UiLocale;

    use super::drop_overlay_label;

    let occupancies = [
        WindowOccupancy::Idle,
        WindowOccupancy::Failed,
        WindowOccupancy::Photo,
        WindowOccupancy::AudioPaused,
        WindowOccupancy::AudioPlaying,
        WindowOccupancy::Video,
        WindowOccupancy::Loading,
    ];
    for single_window in [false, true] {
        for occ in occupancies {
            for (playlist_visible, expected_zh, expected_en) in [
                (
                    false,
                    "松开以打开媒体或字幕",
                    "Drop to Open Media or Subtitles",
                ),
                (
                    true,
                    "拖到播放列表加入队列，其他位置直接打开",
                    "Drop on Playlist to queue, elsewhere to open",
                ),
            ] {
                let zh = drop_overlay_label(UiLocale::ZhHans, playlist_visible, occ, single_window);
                let en = drop_overlay_label(UiLocale::En, playlist_visible, occ, single_window);
                assert_eq!(zh, expected_zh);
                assert_eq!(en, expected_en);
                assert!(!zh.contains("新窗口"));
                assert!(!en.to_ascii_lowercase().contains("new window"));
            }
        }
    }
}

#[test]
fn photo_trash_binding_fires_only_in_unblocked_image_viewport_and_thumb_cache_evicts_trashed_path()
{
    use gpui::{Action, Keystroke};
    use iris_core::keymap::{Keymap, KeymapScheme};
    use iris_core::library::Kind;

    use super::actions::TrashPhoto;
    use super::build_root_key_context;
    use super::viewport::build_viewport_key_context_with_sidebar_modes;

    // 1. Keymap & focus firewall: `photo_trash` (`Delete`) fires ONLY when viewing an image
    //    in an unblocked viewport (never in Video/Audio/idle, text inputs, modals, dir popup,
    //    photo gallery, sidebar keyboard nav, or shortcut recorder).
    let delete_ks = Keystroke::parse("delete").unwrap();
    crate::with_test_app(|cx| {
        for &scheme in KeymapScheme::ALL {
            let mut km = Keymap::default();
            km.scheme = scheme;
            let bindings = super::actions::runtime_bindings(&km, cx);
            let trash_bindings: Vec<_> = bindings
                .iter()
                .filter(|b| TrashPhoto.partial_eq(b.action()))
                .collect();
            assert_eq!(
                trash_bindings.len(),
                1,
                "expected single runtime binding for photo_trash in {scheme:?}"
            );
            assert_eq!(
                trash_bindings[0].match_keystrokes(std::slice::from_ref(&delete_ks)),
                Some(false),
                "photo_trash must bind to `delete` in {scheme:?}"
            );
            let pred = trash_bindings[0]
                .predicate()
                .expect("photo_trash predicate");

            // Allowed: unblocked image viewport (both fit and zoomed).
            for zoomed in [false, true] {
                let ok_ctx = [
                    build_root_key_context(false, false, false),
                    build_viewport_key_context_with_sidebar_modes(
                        false,
                        false,
                        false,
                        false,
                        false,
                        Some(Kind::Photo),
                        zoomed,
                    ),
                ];
                assert!(
                    pred.depth_of(&ok_ctx).is_some(),
                    "photo_trash must match unblocked image viewport (zoomed={zoomed}) in {scheme:?}"
                );
            }

            // Blocked: non-photo media kinds (Video, Audio, Idle).
            for kind in [Some(Kind::Video), Some(Kind::Audio), None] {
                let non_photo_ctx = [
                    build_root_key_context(false, false, false),
                    build_viewport_key_context_with_sidebar_modes(
                        false, false, false, false, false, kind, false,
                    ),
                ];
                assert!(
                    pred.depth_of(&non_photo_ctx).is_none(),
                    "photo_trash must not match non-photo kind {kind:?} in {scheme:?}"
                );
            }

            // Blocked: TextInput, Modal, DirPopup/Gallery, SidebarNav, and ShortcutRecorder.
            for (label, recording, modal, dir_or_gallery, sidebar_nav, typing) in [
                ("text_input", false, false, false, false, true),
                ("modal", false, true, false, false, false),
                ("dir_popup_or_gallery", false, false, true, false, false),
                ("sidebar_nav", false, false, false, true, false),
                ("shortcut_recorder", true, true, false, false, false),
            ] {
                let blocked_ctx = [
                    build_root_key_context(recording, modal, typing),
                    build_viewport_key_context_with_sidebar_modes(
                        modal,
                        dir_or_gallery,
                        sidebar_nav,
                        false,
                        typing,
                        Some(Kind::Photo),
                        false,
                    ),
                ];
                assert!(
                    pred.depth_of(&blocked_ctx).is_none(),
                    "photo_trash must be blocked by {label} in {scheme:?}"
                );
            }
        }
    });

    // 2. `ThumbCache::evict` removes a cached thumbnail, drops pending work, bumps revision,
    //    and prevents a stale in-flight decode from re-inserting the trashed photo.
    use iris_core::media_uri::MediaUri;
    let mut cache = ThumbCache::default();
    let p1 = MediaUri::Local(PathBuf::from("/album/1.jpg"));
    let p2 = MediaUri::Local(PathBuf::from("/album/2.jpg"));
    cache.enqueue_window(vec![p1.clone(), p2.clone()]);
    let batch = cache.pop_next_batch();
    assert_eq!(batch.len(), 2);
    let (job1, uri1) = batch[0].clone();
    let (job2, uri2) = batch[1].clone();
    assert!(cache.finish(job1, uri1, None, Some(dummy_img())));
    assert!(cache.get(&p1).is_some());

    // Evicting cached `p1` removes it immediately and bumps `image_revision`.
    let rev_before = cache.image_revision();
    cache.evict(&p1);
    assert!(cache.get(&p1).is_none());
    assert_ne!(cache.image_revision(), rev_before);

    // Evicting in-flight `p2` causes its late completion to be rejected.
    cache.evict(&p2);
    assert!(!cache.finish(job2, uri2, None, Some(dummy_img())));
    assert!(cache.get(&p2).is_none());
}
