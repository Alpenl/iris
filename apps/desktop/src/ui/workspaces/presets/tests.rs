use super::*;
use iris_app::shortcuts::Command;

#[test]
fn only_a_live_normal_window_with_an_identified_profile_may_use_presets() {
    let profile = Some((45, 7));
    for phase in [
        Phase::Empty,
        Phase::Opening,
        Phase::Playing,
        Phase::Paused,
        Phase::Ended,
        Phase::Failed,
    ] {
        assert_eq!(active_scope(Mode::Normal, phase, profile, false), profile);
    }
    for (mode, phase, prof, choosing) in [
        (Mode::Private, Phase::Playing, profile, false),
        (Mode::Safe, Phase::Playing, profile, false),
        (Mode::Normal, Phase::Closed, profile, false),
        (Mode::Normal, Phase::Playing, profile, true),
        (Mode::Normal, Phase::Playing, None, false),
        (Mode::Normal, Phase::Playing, Some((0, 7)), false),
        (Mode::Normal, Phase::Playing, Some((45, 0)), false),
    ] {
        assert_eq!(active_scope(mode, phase, prof, choosing), None);
    }
    #[cfg(feature = "devtools")]
    assert_eq!(
        active_scope(Mode::Probe, Phase::Playing, profile, false),
        None
    );
}

#[test]
fn removal_or_session_replacement_restores_instead_of_replaying_a_personal_layout() {
    let profile = (45, 7);
    let mut layout = Slot::Browse.layout(None).unwrap();
    layout.change(Edit::Clock);
    layout.change(Edit::Source);
    let personal = Saved { profile, layout };
    let previous = Some(Slot::Compare);
    let (slot, selected) = Saved::next(previous, profile, Some(&personal))
        .unwrap()
        .unwrap();
    assert_eq!(slot, Slot::Personal);
    assert_eq!(selected.layout, personal.layout);
    assert!(selected.current(Some(profile)));
    assert!(!selected.current(None));
    for changed in [(45, 8), (46, 7)] {
        assert!(!selected.current(Some(changed)));
        assert!(
            Saved::next(previous, changed, Some(&personal))
                .unwrap()
                .is_none()
        );
    }
    assert!(Saved::next(previous, profile, None).unwrap().is_none());
    assert!(
        Saved::next(Some(slot), profile, Some(&personal))
            .unwrap()
            .is_none()
    );
}

#[test]
fn cycle_reserves_a_way_home_even_after_a_personal_layout_is_saved() {
    assert_eq!(Slot::next(None, false), Some(Slot::Browse));
    assert_eq!(Slot::next(Some(Slot::Browse), false), Some(Slot::Compare));
    assert_eq!(Slot::next(Some(Slot::Compare), false), None);
    assert_eq!(Slot::next(Some(Slot::Compare), true), Some(Slot::Personal));
    assert_eq!(Slot::next(Some(Slot::Personal), true), None);
}

#[test]
fn no_configuration_can_turn_a_media_button_into_a_file_or_system_action() {
    let valid = [
        "toggle_mute",
        "toggle_pause",
        "open_prev",
        "open_next",
        "frame_back",
        "frame_forward",
        "seek_back",
        "seek_forward",
    ]
    .map(str::to_owned);
    let buttons = model::approved_buttons(&valid).unwrap();
    assert_eq!(buttons.len(), 8);
    assert_eq!(buttons[0], Command::ToggleMute);
    assert_eq!(buttons[7], Command::SeekForward);
    let mut too_many = valid.to_vec();
    too_many.push("toggle_fullscreen".to_owned());
    assert_eq!(model::approved_buttons(&too_many), None);
    assert_eq!(model::approved_buttons(&[]), None);
    for forbidden in [
        "open_file",
        "open_folder",
        "open_settings",
        "quit",
        "cycle_preset",
        "photo_trash",
        "plugin.example",
        "toggle_pause",
    ] {
        let bad = [forbidden.to_owned(), "toggle_pause".to_owned()];
        assert_eq!(model::approved_buttons(&bad), None);
    }
}

#[test]
fn the_two_host_layouts_select_routes_without_opening_a_source_or_window() {
    let browse = Slot::Browse.layout(None).unwrap();
    let compare = Slot::Compare.layout(None).unwrap();
    assert_eq!(browse.source, Source::Folder);
    assert_eq!(browse.reference, Reference::Play);
    assert_eq!(compare.source, Source::Webdav);
    assert_eq!(compare.reference, Reference::Preview);
    assert_ne!(browse.left, compare.left);
    assert_ne!(browse.buttons, compare.buttons);
    assert!(Slot::Personal.layout(None).is_err());
    let mut draft = compare.clone();
    draft.change(Edit::Source);
    draft.change(Edit::Reference);
    draft.change(Edit::Side);
    draft.change(Edit::Buttons);
    assert_ne!(draft, compare);
    assert_eq!(Slot::Personal.layout(Some(&draft)).unwrap(), draft);
    assert_eq!(Slot::Compare.layout(None).unwrap(), compare);
}

#[test]
fn imports_cannot_supply_code_authority_paths_or_unrelated_commands() {
    let layout = Slot::Browse.layout(None).unwrap();
    let doc = serde_json::to_value(&layout).unwrap();
    for (key, value) in [
        ("source", serde_json::json!("https://example.invalid/")),
        ("reference", serde_json::json!("remote")),
        ("plugin_id", serde_json::json!("example")),
        ("permissions", serde_json::json!(["media_source"])),
        ("entry", serde_json::json!("plugin.wasm")),
        ("buttons", serde_json::json!(["photo_trash"])),
        ("buttons", serde_json::json!(["cycle_preset"])),
        (
            "buttons",
            serde_json::json!(["toggle_pause", "toggle_pause"]),
        ),
        ("buttons", serde_json::json!([])),
    ] {
        let mut bad = doc.clone();
        bad[key] = value;
        assert!(Layout::read(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
    let mut ordered = doc;
    ordered["buttons"] = serde_json::json!(["toggle_mute", "toggle_pause"]);
    let layout = Layout::read(&serde_json::to_vec(&ordered).unwrap()).unwrap();
    assert_eq!(layout.buttons, [Command::ToggleMute, Command::TogglePause]);
    assert_eq!(layout.surface().commands, layout.buttons);
    assert!(Layout::read(br#"{"left":false,"left":true,"clock":true,"source":"folder","reference":"play","buttons":["toggle_pause"]}"#).is_err());
    assert!(Layout::read(&vec![b' '; LIMIT + 1]).is_err());
}

#[test]
fn hidden_routes_and_stale_editor_actions_are_not_available_after_mount_changes() {
    let mut layout = Slot::Browse.layout(None).unwrap();
    layout.source = Source::Hidden;
    layout.reference = Reference::Hidden;
    let mut host = Mounted {
        slot: Slot::Browse,
        saved: Saved {
            profile: (1, 2),
            layout: layout.clone(),
        },
        editor: None,
    };
    assert!(host.actions() == [Action::Edit, Action::Next]);
    host.editor = Some(Editor {
        draft: layout,
        notice: None,
        transfer: None,
    });
    assert!(!host.actions().contains(&Action::Forget));
    assert!(!host.actions().contains(&Action::Next));
    host.slot = Slot::Personal;
    assert!(host.actions().contains(&Action::Forget));
    host.editor = None;
    assert!(!host.actions().contains(&Action::Forget));
    assert!(!host.actions().contains(&Action::Apply));
}

#[test]
fn built_in_colors_roundtrip_without_leaking_into_the_other_window_or_the_editor() {
    use crate::ui::kit::UiSize;

    let base = Appearance::default()
        .with_size(UiSize::Large)
        .with_english(true);
    let peer = Slot::Compare.layout(None).unwrap();
    let mut draft = Slot::Browse.layout(None).unwrap();
    assert!(draft.theme().is_none());
    assert!(serde_json::to_value(&draft).unwrap().get("theme").is_none());
    let original_buttons = draft.buttons.clone();
    for (id, expected) in [
        ("graphite", 0x0e0f11),
        ("oled", 0x000000),
        ("studio", 0x141312),
        ("glacier", 0x0b0e14),
        ("daylight", 0xf5f6f8),
        ("paper", 0xefece6),
    ] {
        draft.change(Edit::Theme);
        let raw = serde_json::to_vec(&draft).unwrap();
        let imported = Layout::read(&raw).unwrap();
        assert_eq!(imported.theme.as_deref(), Some(id));
        assert_eq!(imported.buttons, original_buttons);
        let colors = imported.theme().unwrap().colors();
        assert_eq!(colors.window, expected);
        let overlay = base.with_palette(colors);
        assert_eq!(overlay.metrics(), base.metrics());
        assert!(overlay.english());
        assert!(peer.theme().is_none());
        assert_eq!(base.colors().window, 0x0e0f11);
    }
    draft.change(Edit::Theme);
    assert_eq!(draft, Slot::Browse.layout(None).unwrap());
    assert_eq!(peer, Slot::Compare.layout(None).unwrap());
}

#[test]
fn a_personal_preset_cannot_name_a_plugin_theme_or_inject_colors() {
    let mut value = serde_json::to_value(Slot::Compare.layout(None).unwrap()).unwrap();
    for theme in [
        serde_json::json!("self"),
        serde_json::json!("plugin:example.slate-minimal"),
        serde_json::json!("unrecognized"),
        serde_json::json!({"window_bg": "#000000"}),
        serde_json::Value::Null,
    ] {
        value["theme"] = theme;
        assert!(Layout::read(&serde_json::to_vec(&value).unwrap()).is_err());
    }
}

#[test]
fn preset_slot_label_matches_zh_and_en_for_all_slots() {
    let zh = Appearance::default();
    let en = Appearance::default().with_english(true);
    for (slot, zh_label, en_label, active) in [
        (None, "默认", "Default", false),
        (Some(Slot::Browse), "浏览", "Browse", true),
        (Some(Slot::Compare), "逐帧对照", "Compare frames", true),
        (Some(Slot::Personal), "我的预设", "My preset", true),
    ] {
        assert_eq!(preset_slot_label(slot, zh), (zh_label, active));
        assert_eq!(preset_slot_label(slot, en), (en_label, active));
    }
}

#[test]
fn preset_mutation_and_transfer_gates_enforce_modal_choosing_editing_and_installed_workbench() {
    let scope = Some((45, 7));
    let idle_browse = ActiveKind::Host {
        slot: Slot::Browse,
        editing: false,
        transferring: false,
    };
    let editing_browse = ActiveKind::Host {
        slot: Slot::Browse,
        editing: true,
        transferring: false,
    };
    let transferring_browse = ActiveKind::Host {
        slot: Slot::Browse,
        editing: true,
        transferring: true,
    };

    // IR-092: select_preset_id / save / delete refuse modal_open, choosing, closed scope, and editing.
    assert_eq!(
        preset_mutation_gate(scope, false, false, idle_browse),
        PresetGate::Allow
    );
    assert_eq!(
        preset_mutation_gate(scope, true, false, idle_browse),
        PresetGate::BlockedUnavailable
    );
    assert_eq!(
        preset_mutation_gate(scope, false, true, idle_browse),
        PresetGate::BlockedUnavailable
    );
    assert_eq!(
        preset_mutation_gate(None, false, false, idle_browse),
        PresetGate::BlockedUnavailable
    );
    assert_eq!(
        preset_mutation_gate(scope, false, false, editing_browse),
        PresetGate::BlockedEditing
    );

    // IR-094: transfer gate blocks modal/choosing/in-flight transfer and distinguishes Installed workbench.
    assert_eq!(
        preset_transfer_gate(scope, false, false, ActiveKind::None),
        TransferGate::Allow
    );
    assert_eq!(
        preset_transfer_gate(scope, false, false, editing_browse),
        TransferGate::Allow
    );
    assert_eq!(
        preset_transfer_gate(scope, true, false, ActiveKind::None),
        TransferGate::BlockedUnavailable
    );
    assert_eq!(
        preset_transfer_gate(scope, false, true, ActiveKind::None),
        TransferGate::BlockedUnavailable
    );
    assert_eq!(
        preset_transfer_gate(scope, false, false, transferring_browse),
        TransferGate::BlockedUnavailable
    );
    assert_eq!(
        preset_transfer_gate(scope, false, false, ActiveKind::Installed),
        TransferGate::BlockedInstalledWorkbench
    );

    // IR-094: deleting the personal preset resets the workspace ONLY when Slot::Personal is active.
    assert!(should_restore_on_personal_delete(ActiveKind::Host {
        slot: Slot::Personal,
        editing: false,
        transferring: false,
    }));
    for keep in [
        ActiveKind::None,
        ActiveKind::Installed,
        idle_browse,
        ActiveKind::Host {
            slot: Slot::Compare,
            editing: false,
            transferring: false,
        },
    ] {
        assert!(!should_restore_on_personal_delete(keep));
    }
}
