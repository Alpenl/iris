use super::{
    AppRig, Capability, CommandSpec, PluginContext, build_routed_wat, package_zip, wait_until,
};
use std::{collections::BTreeMap, time::Instant};

fn submit(rig: &mut AppRig, action: Option<&str>, value: &str) -> bool {
    rig.ctrl
        .submit_active_modal(
            PluginContext {
                player: &mut rig.player,
                store: &mut rig.store,
                settings: &rig.settings,
                active_source: &mut rig.active_source,
                ownership: None,
            },
            action.map(str::to_owned),
            |_, _| BTreeMap::from([("host".into(), value.into())]),
            Instant::now(),
        )
        .domain
        .modal_changed
}

#[test]
fn repeated_modal_reply_releases_submission_but_another_plugin_does_not() {
    let pid = "demo.status";
    let open = r#"{"ok":[{"command":"open_modal","modal":{"id":"connect","title":"Connect","secondary_actions":[{"id":"probe","label":"Test"}]}}]}"#;
    let probed = r#"{"ok":[{"command":"open_modal","modal":{"id":"connect","title":"Connect","secondary_actions":[{"id":"probe","label":"Test"}],"status":{"text":"Online"}}}]}"#;
    let wat = build_routed_wat(
        &[(b"open_mdl", open), (b"do_probe", probed)],
        r#"{"ok":[]}"#,
    );
    let package = package_zip(
        pid,
        &[Capability::UiModal],
        &[CommandSpec {
            id: "open_mdl".into(),
            title: "Open".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("modal-receipts");
    rig.install_zip_dormant(pid, &package);
    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        pid,
        "open_mdl",
        Instant::now(),
    );
    wait_until("active modal", || {
        rig.poll(Instant::now());
        rig.ctrl.window().active_modal().is_some()
    });

    for changed in [true, false] {
        assert!(submit(&mut rig, Some("probe"), "do_probe"));
        assert!(rig.ctrl.modal().is_submitting(pid, "connect"));
        wait_until("submission acknowledged", || {
            let out = rig.poll(Instant::now());
            if !out.domain.modal_changed {
                return false;
            }
            assert_eq!(out.dirty_slots.modal, changed);
            !rig.ctrl.modal().is_submitting(pid, "connect")
        });
        let modal = rig.ctrl.window().active_modal().unwrap().1;
        assert_eq!(rig.ctrl.modal().status(modal).unwrap().text, "Online");
    }

    // The primary submission receives no reply. A catalogue update must not be
    // mistaken for one, even though plugin discovery invalidates view slots.
    assert!(submit(&mut rig, None, "pending"));
    let other = package_zip("demo.other", &[], &[], &[], None, &wat);
    rig.install_zip("demo.other", &other);
    assert!(rig.ctrl.modal().is_submitting(pid, "connect"));
    assert!(!submit(&mut rig, None, "pending"));
}

#[test]
fn modal_update_precedes_show_toast_while_toast_only_reply_stays_inline() {
    use super::PluginSideEffect;

    let pid = "demo.modal_toast";
    let open = r#"{"ok":[{"command":"open_modal","modal":{"id":"connect","title":"Connect"}}]}"#;
    let update_and_toast = r#"{"ok":[{"command":"open_modal","modal":{"id":"connect","title":"Connect","status":{"text":"Updated"}}},{"command":"show_toast","message":"toast_reason"}]}"#;
    let toast_only = r#"{"ok":[{"command":"show_toast","message":"bad_input"}]}"#;
    let wat = build_routed_wat(
        &[
            (b"open_mdl", open),
            (b"upd_tost", update_and_toast),
            (b"err_only", toast_only),
        ],
        r#"{"ok":[]}"#,
    );
    let package = package_zip(
        pid,
        &[Capability::UiModal, Capability::Notifications],
        &[CommandSpec {
            id: "open_mdl".into(),
            title: "Open".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("modal-toast-order");
    rig.install_zip_dormant(pid, &package);
    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        pid,
        "open_mdl",
        Instant::now(),
    );
    wait_until("active modal", || {
        rig.poll(Instant::now());
        rig.ctrl.window().active_modal().is_some()
    });

    // 1. Reply with BOTH updated OpenModal AND ShowToast: modal updates first, so ShowToast
    //    is emitted as a normal toast rather than hijacked as an inline submission error.
    assert!(submit(&mut rig, None, "upd_tost"));
    let mut saw_toast = false;
    wait_until("modal updated and toast emitted", || {
        let out = rig.poll(Instant::now());
        saw_toast |= out.effects.iter().any(|e| {
            matches!(
                e,
                PluginSideEffect::ShowToast { message, is_error: false } if message == "toast_reason"
            )
        });
        saw_toast && !rig.ctrl.modal().is_submitting(pid, "connect")
    });
    let modal = rig.ctrl.window().active_modal().unwrap().1;
    assert_eq!(rig.ctrl.modal().status(modal).unwrap().text, "Updated");
    assert_eq!(rig.ctrl.modal().error(), None);

    // 2. Reply with ONLY ShowToast while submitting: routed inline to the active modal error.
    assert!(submit(&mut rig, None, "err_only"));
    let mut leaked_toast = false;
    wait_until("toast-only reply becomes inline modal error", || {
        let out = rig.poll(Instant::now());
        leaked_toast |= out.effects.iter().any(
            |e| matches!(e, PluginSideEffect::ShowToast { message, .. } if message == "bad_input"),
        );
        !rig.ctrl.modal().is_submitting(pid, "connect")
    });
    assert!(!leaked_toast);
    assert_eq!(rig.ctrl.modal().error(), Some("bad_input"));
}

#[test]
fn reset_theme_plugins_and_modals_delivers_modal_cancel_to_non_theme_plugin_and_localizes_size_limit()
 {
    use super::PluginSideEffect;
    use iris_core::locale::UiLocale;

    let pid = "demo.non_theme_modal";
    let open = r#"{"ok":[{"command":"open_modal","modal":{"id":"connect","title":"Connect"}}]}"#;
    let on_cancel = r#"{"ok":[{"command":"show_toast","message":"cancelled_connect"}]}"#;
    let wat = build_routed_wat(
        &[(b"open_mdl", open), (b"l_cancel", on_cancel)],
        r#"{"ok":[]}"#,
    );
    let package = package_zip(
        pid,
        &[Capability::UiModal, Capability::Notifications],
        &[CommandSpec {
            id: "open_mdl".into(),
            title: "Open".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("modal-cancel-and-locale");
    rig.install_zip(pid, &package);
    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        pid,
        "open_mdl",
        Instant::now(),
    );
    wait_until("active modal opened", || {
        rig.poll(Instant::now());
        rig.ctrl.window().active_modal().is_some()
    });

    // 1. Oversized form submission localizes its inline error message under English and ZhHans.
    let oversized = "x".repeat(iris_api::TEXT_FORM_BYTES + 1);
    rig.ctrl.set_locale(UiLocale::En);
    assert!(submit(&mut rig, None, &oversized));
    assert_eq!(
        rig.ctrl.modal().error(),
        Some("Form input exceeds the size limit. Shorten it and try again.")
    );
    assert!(!rig.ctrl.modal().is_submitting(pid, "connect"));

    rig.ctrl.set_locale(UiLocale::ZhHans);
    assert!(submit(&mut rig, None, &oversized));
    assert_eq!(
        rig.ctrl.modal().error(),
        Some("表单内容超过限制，请缩短后再提交。")
    );

    // 2. `reset_theme_plugins_and_modals` closes the surviving non-theme plugin's active modal
    //    via `close_modal` + `apply_poll_report` so the live guest receives `HostEvent::ModalCancel`.
    let (disabled, reset_out) = rig.ctrl.reset_theme_plugins_and_modals(
        &mut rig.player,
        &mut rig.store,
        &mut rig.settings,
        &mut rig.active_source,
        Instant::now(),
    );
    assert!(disabled.is_empty());
    assert!(reset_out.domain.modal_changed);
    assert!(rig.ctrl.window().active_modal().is_none());

    let mut saw_cancel_ack = reset_out.effects.iter().any(|e| {
        matches!(
            e,
            PluginSideEffect::ShowToast { message, .. } if message == "cancelled_connect"
        )
    });
    wait_until("surviving guest received HostEvent::ModalCancel", || {
        let out = rig.poll(Instant::now());
        saw_cancel_ack |= out.effects.iter().any(|e| {
            matches!(
                e,
                PluginSideEffect::ShowToast { message, .. } if message == "cancelled_connect"
            )
        });
        saw_cancel_ack
    });
}
