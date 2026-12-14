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
        rig.ctrl.active_modal().is_some()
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
        let modal = rig.ctrl.active_modal().unwrap().1;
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
