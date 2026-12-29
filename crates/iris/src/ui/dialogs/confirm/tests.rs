use super::*;
use crate::ui::kit::text_buffer::TextInputBuffers;
use crate::ui::overlays::OverlayState;
use crate::ui::state::{EscapeStep, PluginFormLayer, dialog_keys, settings_keys};
use iris_app::WorkbenchController;
use iris_core::media_uri::MediaUri;
use iris_core::preset::PresetOrigin;

fn dialog(action: DestructiveAction) -> BuiltinDialog {
    BuiltinDialog::ConfirmDestructive(Confirmation(Rc::new(action)))
}

#[test]
fn irreversible_reset_requires_an_explicit_answer_from_the_displayed_session() {
    let mut keymap = Keymap::default();
    keymap.overrides.insert("seek_back".into(), "alt-8".into());
    let mut wb = WorkbenchController::new(Default::default(), keymap);
    let mut overlays = OverlayState::default();
    let reset = || dialog(DestructiveAction::ResetShortcuts(wb.keymap().clone()));
    let cancelled = reset();
    overlays.open_dialog_over_settings(cancelled.clone());
    assert!(cancelled.is_confirmation());
    assert!(!cancelled.has_input(dialog_keys::URL));
    assert!(cancelled.answer(None, true).is_none());
    assert!(matches!(
        cancelled.answer(overlays.dialog.as_ref(), false),
        Some(Answer::Cancelled)
    ));
    assert!(overlays.close_dialog(&mut TextInputBuffers::default()));
    let displayed = reset();
    overlays.open_dialog_over_settings(displayed.clone());
    // Even an identical replacement cannot inherit the previous click.
    assert!(cancelled.answer(overlays.dialog.as_ref(), true).is_none());
    assert!(wb.keymap().has_overrides());
    let Some(Answer::Execute(DestructiveAction::ResetShortcuts(expected))) =
        displayed.answer(overlays.dialog.as_ref(), true)
    else {
        panic!("missing explicit reset")
    };
    assert!(shortcuts_current(expected, wb.keymap()));
    assert!(overlays.close_dialog(&mut TextInputBuffers::default()));
    assert!(wb.reset_all_shortcuts().is_some());
    assert!(!wb.keymap().has_overrides());
    assert!(displayed.answer(overlays.dialog.as_ref(), true).is_none());
}

#[test]
fn shortcut_count_includes_inactive_and_extra_only_targets_once_and_guards_rebinding() {
    let mut map = Keymap::default();
    map.overrides.insert("seek_back".into(), "alt-8".into());
    map.extra_bindings
        .insert("seek_back".into(), vec!["alt-9".into()]);
    map.extra_bindings
        .insert("preset:cinema".into(), vec!["alt-7".into()]);
    let action = DestructiveAction::ResetShortcuts(map.clone());
    for loc in [UiLocale::ZhHans, UiLocale::En] {
        assert!(action.labels(loc).1.contains('2'));
    }
    let mut replacement = map.clone();
    replacement
        .overrides
        .insert("seek_back".into(), "alt-6".into());
    assert_eq!(replacement.custom_target_count(), map.custom_target_count());
    assert!(!shortcuts_current(&map, &replacement));
    assert!(!shortcuts_current(&Keymap::default(), &Keymap::default()));
}

#[test]
fn escape_peels_the_confirmation_and_never_clears_the_other_windows_field() {
    for settings in [false, true] {
        let mut overlays = OverlayState {
            settings_open: true,
            ..Default::default()
        };
        let mut fields = TextInputBuffers::default();
        let displayed = dialog(DestructiveAction::ClearRecent {
            origin: if settings {
                HistoryOrigin::Settings(3)
            } else {
                HistoryOrigin::Home(3)
            },
            recent: Vec::new(),
        });
        let key = if settings {
            "other-window"
        } else {
            settings_keys::GLOBAL_SEARCH
        };
        fields.select_form(key.into(), None);
        let step = if settings {
            overlays.open_dialog_over_settings_with_inputs(displayed.clone(), &mut fields);
            overlays.dismiss_settings_escape(&mut fields)
        } else {
            overlays.open_dialog_with_inputs(displayed.clone(), &mut fields);
            overlays.dismiss_next_escape(&mut fields, PluginFormLayer::None, false, true)
        };
        assert_eq!(step, EscapeStep::CloseBuiltinDialog);
        assert!(overlays.settings_open);
        assert_eq!(fields.active_form_key(), Some(key));
        assert!(displayed.answer(overlays.dialog.as_ref(), true).is_none());
    }
}

#[test]
fn preset_reusing_the_same_id_and_name_is_not_the_confirmed_preset() {
    let preset = WorkspacePreset {
        id: "cinema".into(),
        name: "Cinema".into(),
        description: String::new(),
        origin: PresetOrigin::Custom,
        layout: None,
        playback: None,
        plugins: None,
        open_source: None,
    };
    let mut replacement = preset.clone();
    replacement.layout = Some(Default::default());
    assert!(preset_current(&preset, Some(&preset)));
    assert!(!preset_current(&preset, None));
    assert!(!preset_current(&preset, Some(&replacement)));
    replacement.origin = PresetOrigin::Builtin;
    assert!(!preset_current(&replacement, Some(&replacement)));
    let action = DestructiveAction::DeletePreset(Box::new(preset));
    assert!(action.labels(UiLocale::ZhHans).0.contains("Cinema"));
}

fn record() -> SafeModePluginRecord {
    SafeModePluginRecord {
        plugin_id: "demo".into(),
        installation_id: Some("install-1".into()),
        name: Some("Demo".into()),
        version: Some("0.0.1".into()),
        bundled: false,
        commit_state: None,
        fault_suspended: false,
        consecutive_init_failures: 0,
        record_error: None,
    }
}

#[test]
fn safe_mode_rechecks_the_installation_and_rejects_protected_packages() {
    let expected = record();
    assert!(safe_target_current(
        &expected,
        std::slice::from_ref(&expected)
    ));
    assert!(!safe_target_current(&expected, &[]));
    let replacement = SafeModePluginRecord {
        installation_id: Some("install-2".into()),
        ..record()
    };
    assert!(!safe_target_current(&expected, &[replacement]));
    for unsafe_target in [
        SafeModePluginRecord {
            bundled: true,
            ..record()
        },
        SafeModePluginRecord {
            installation_id: None,
            ..record()
        },
        SafeModePluginRecord {
            record_error: Some(iris_api::v2::ErrorCode::StaleHandle),
            ..record()
        },
    ] {
        assert!(!safe_target_current(
            &unsafe_target,
            std::slice::from_ref(&unsafe_target)
        ));
    }
}

#[test]
fn uninstall_keeps_data_by_default_and_needs_a_fresh_click_after_switching() {
    let mut overlays = OverlayState::default();
    let displayed = BuiltinDialog::uninstall(UninstallTarget::SafeMode(record()));
    overlays.open_dialog_over_settings(displayed.clone());
    assert!(matches!(
        displayed,
        BuiltinDialog::ConfirmUninstallPlugin {
            keep_data: true,
            ..
        }
    ));
    let Some(BuiltinDialog::ConfirmUninstallPlugin { keep_data, .. }) = &mut overlays.dialog else {
        panic!("uninstall expected")
    };
    *keep_data = false;
    assert!(displayed.answer(overlays.dialog.as_ref(), true).is_none());
    let delete_all = overlays.dialog.clone().unwrap();
    assert!(matches!(
        delete_all.answer(overlays.dialog.as_ref(), true),
        Some(Answer::Uninstall {
            keep_data: false,
            ..
        })
    ));
    assert!(overlays.close_dialog(&mut TextInputBuffers::default()));
    let replacement = BuiltinDialog::uninstall(UninstallTarget::SafeMode(record()));
    overlays.open_dialog_over_settings(replacement.clone());
    assert!(displayed.answer(overlays.dialog.as_ref(), true).is_none());
    assert!(matches!(
        replacement.answer(overlays.dialog.as_ref(), true),
        Some(Answer::Uninstall {
            keep_data: true,
            ..
        })
    ));
}

#[test]
fn history_prompts_explain_distinct_consequences_without_logging_the_media() {
    let recent = DestructiveAction::ClearRecent {
        origin: HistoryOrigin::Sidebar(1),
        recent: vec![MediaUri::Local("private-film.mp4".into())],
    };
    let prune = DestructiveAction::PruneMissing(HistoryOrigin::Sidebar(1));
    let progress = DestructiveAction::ClearProgress(HistoryOrigin::Settings(1));
    for loc in [UiLocale::ZhHans, UiLocale::En] {
        assert!(recent.labels(loc).1.contains(loc.pick("系统", "system")));
        assert!(
            prune
                .labels(loc)
                .1
                .contains(loc.pick("硬盘", "disconnected drives"))
        );
        assert!(
            progress
                .labels(loc)
                .1
                .contains(loc.pick("不能恢复", "cannot be undone"))
        );
    }
    assert!(!format!("{:?}", dialog(recent)).contains("private-film"));
}

#[test]
fn backup_confirmation_reports_the_snapshot_and_never_accepts_a_stale_or_cancelled_prompt() {
    let present = BackupSelection {
        keymap: true,
        settings: false,
        bookmarks: false,
        presets: false,
    };
    let prompt = || {
        let (tx, rx) = oneshot::channel();
        let action = DestructiveAction::RestoreBackup {
            present,
            shortcut_count: 7,
            confirmed: Cell::new(Some(tx)),
        };
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            assert_eq!(
                action.labels(loc).1,
                s_bk::confirm_restore_warning(loc, present, 7)
            );
        }
        (dialog(action), rx)
    };
    let (old, mut old_result) = prompt();
    let (current, mut current_result) = prompt();
    assert!(old.answer(Some(&current), true).is_none());
    assert!(matches!(
        current.answer(Some(&current), false),
        Some(Answer::Cancelled)
    ));
    drop(old);
    drop(current);
    assert!(old_result.try_recv().is_err());
    assert!(current_result.try_recv().is_err());
}

#[test]
fn restore_uses_only_validated_sections_and_rejects_partial_supersession() {
    let bytes = br#"{"schema_version":1,"app_version":"0.0.1","sections":{"settings_conf":"theme_id = daylight","keymap_json":"broken","bookmarks":[]}}"#;
    let selected = BackupSelection {
        keymap: false,
        ..BackupSelection::all()
    };
    let present = selected_sections(bytes, selected).unwrap();
    assert_eq!(
        present,
        BackupSelection {
            presets: false,
            ..selected
        }
    );
    assert!(selected_sections(bytes, BackupSelection::all()).is_err());
    assert!(selected_sections(b"{", selected).is_err());
    assert!(still_selected(selected, selected, present, Some(selected)));
    // A later presets-only save did not touch any section in this file.
    assert!(still_selected(selected, selected, present, Some(present)));
    let replaced = BackupSelection {
        bookmarks: false,
        ..selected
    };
    assert!(!still_selected(selected, selected, present, Some(replaced)));
    assert!(!still_selected(replaced, selected, present, Some(selected)));
    assert!(!still_selected(selected, selected, present, None));
}
