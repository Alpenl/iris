use super::{
    AppRig, Capability, CommandSpec, PluginContext, build_routed_wat, package_zip, wait_until,
};
use std::{
    collections::BTreeMap,
    net::{TcpListener, TcpStream},
    time::Instant,
};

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

fn open_connect(rig: &mut AppRig, pid: &str) {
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
        rig.ctrl
            .window()
            .active_modal()
            .is_some_and(|(p, m)| p == pid && m.id == "connect" && m.status.is_none())
    });
}

fn close_connect(rig: &mut AppRig) {
    rig.ctrl
        .cancel_active_modal(
            PluginContext {
                player: &mut rig.player,
                store: &mut rig.store,
                settings: &rig.settings,
                active_source: &mut rig.active_source,
                ownership: None,
            },
            Instant::now(),
        )
        .unwrap();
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
    open_connect(&mut rig, pid);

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

    // A refused send must unlock the draft without a response from the guest.
    assert!(submit(&mut rig, Some("invalid action"), "ignored"));
    assert!(!rig.ctrl.modal().is_submitting(pid, "connect"));

    // The primary submission receives no reply.
    assert!(submit(&mut rig, None, "pending"));
    // Asking to retry a healthy plugin delivers an unrelated BadState notice.
    rig.ctrl.retry_suspended_plugin(pid).unwrap();
    wait_until("unrelated plugin failure", || {
        let out = rig.poll(Instant::now());
        assert!(rig.ctrl.modal().is_submitting(pid, "connect"));
        out.effects.iter().any(|effect| {
            matches!(
                effect, super::PluginSideEffect::ShowToast { message, .. } if message.contains(pid)
            )
        })
    });
    // Plugin discovery invalidates view slots without replying to the form.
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
    let refresh = r#"{"ok":[{"command":"open_modal","modal":{"id":"connect","title":"Refreshed"}},{"command":"show_toast","message":"toast_reason"}]}"#;
    let toast_only = r#"{"ok":[{"command":"show_toast","message":"bad_input"}]}"#;
    let wat = build_routed_wat(
        &[
            (b"open_mdl", open),
            (b"upd_tost", update_and_toast),
            (b"err_only", toast_only),
            (b"notice_x", refresh),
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
    open_connect(&mut rig, pid);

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

    // A changed or repeated presentation from a different turn must still
    // refresh the view and notify the user without acknowledging this submit.
    assert!(submit(&mut rig, None, "pending"));
    rig.ctrl.modal_mut().take_focus_pending();
    for _ in 0..2 {
        let report = rig.ctrl.window().send_to(
            pid,
            iris_api::v2::HostEvent::Action {
                id: "notice_x".into(),
                value: None,
                snapshot: None,
            },
        );
        assert!(report.notices.is_empty());
        wait_until("independent toast", || {
            let out = rig.poll(Instant::now());
            assert!(rig.ctrl.modal().is_submitting(pid, "connect"));
            out.effects.iter().any(|e| matches!(e, PluginSideEffect::ShowToast { message, .. } if message == "toast_reason"))
        });
        assert_eq!(
            rig.ctrl.window().active_modal().unwrap().1.title,
            "Refreshed"
        );
        assert!(!rig.ctrl.modal().focus_pending());
    }
    close_connect(&mut rig);
    open_connect(&mut rig, pid);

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
    open_connect(&mut rig, pid);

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

const ASYNC_PLUGIN: &str = "demo.reopened";

fn async_modal_rig() -> (AppRig, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let authorize =
        serde_json::json!({"ok":[{"command":"request_origin","request_id":"1","origin":origin}]})
            .to_string();
    let task = |path: &str| {
        let request = serde_json::json!({
            "operation":"http_start", "method":"GET",
            "url":format!("{origin}/{path}"), "origin_grant":"{{GRANT}}"
        });
        format!("{{{{SUBMIT}}}}{request}")
    };
    let open =
        serde_json::json!({"command":"open_modal","modal":{"id":"connect","title":"Connect"}});
    let marked = |marker: &str, command: serde_json::Value| {
        serde_json::json!({"ok":[command,{"command":"set_statuses","badges":[{"id":"delivery","text":marker}]}]}).to_string()
    };
    let wat = build_routed_wat(
        &[
            (b"auth_org", &authorize),
            (b"open_mdl", &serde_json::json!({"ok":[open]}).to_string()),
            (b"old_form", &task("old")),
            (b"new_form", &task("new")),
            (b"old_same", &marked("old_same", open)),
            (
                b"old_edit",
                &marked(
                    "old_edit",
                    serde_json::json!({"command":"open_modal","modal":{"id":"connect","title":"Old"}}),
                ),
            ),
            (
                b"old_shut",
                &marked(
                    "old_shut",
                    serde_json::json!({"command":"close_modal","id":"connect"}),
                ),
            ),
            (
                b"old_fail",
                &marked(
                    "old_fail",
                    serde_json::json!({"command":"show_toast","message":"Old failure"}),
                ),
            ),
            (
                b"new_done",
                &marked(
                    "new_done",
                    serde_json::json!({"command":"open_modal","modal":{"id":"connect","title":"Connect","status":{"text":"Saved"}}}),
                ),
            ),
        ],
        r#"{"ok":[]}"#,
    );
    let pid = ASYNC_PLUGIN;
    let package = package_zip(
        pid,
        &[
            Capability::UiModal,
            Capability::NetHttp,
            Capability::UiStatus,
            Capability::Notifications,
        ],
        &["auth_org", "open_mdl"].map(|id| CommandSpec {
            id: id.into(),
            title: id.into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }),
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("reopened-modal");
    rig.install_zip(pid, &package);
    rig.authorize_loopback_origin(pid, "auth_org");

    (rig, listener)
}

// Each connection holds a real guest task until the test sends its receipt.
fn start(rig: &mut AppRig, listener: &TcpListener, path: &str) -> TcpStream {
    use std::io::{BufRead, BufReader};
    use std::time::Duration;
    let pid = ASYNC_PLUGIN;
    open_connect(rig, pid);
    assert!(submit(rig, None, &format!("{path}_form")));
    assert!(rig.ctrl.modal().is_submitting(pid, "connect"));
    let mut socket = None;
    wait_until("submitted HTTP request", || {
        socket = listener.accept().ok();
        socket.is_some()
    });
    let stream = socket.unwrap().0;
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut lines = BufReader::new(&stream).lines();
    assert_eq!(
        lines.next().unwrap().unwrap(),
        format!("GET /{path} HTTP/1.1")
    );
    while !lines.next().unwrap().unwrap().is_empty() {}
    stream
}

fn reply(rig: &mut AppRig, mut stream: TcpStream, marker: &str) {
    use std::io::Write;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nX-Receipt: {marker}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    drop(stream);
    delivered(rig, marker);
}

fn delivered(rig: &mut AppRig, marker: &str) {
    let mut effects = Vec::new();
    wait_until("independent badge from the response", || {
        effects.extend(rig.poll(Instant::now()).effects);
        rig.ctrl
            .window()
            .status_badges()
            .iter()
            .any(|(p, b)| *p == ASYNC_PLUGIN && b.id == "delivery" && b.text == marker)
    });
    assert!(effects.is_empty(), "{marker} escaped as a toast");
}

#[test]
fn late_submission_cannot_acknowledge_or_replace_a_reopened_modal() {
    let pid = ASYNC_PLUGIN;
    let (mut rig, listener) = async_modal_rig();

    // Even an immediate guest response can be waiting in the host inbox when
    // the user dismisses the form. It must not reopen a closed dialog.
    open_connect(&mut rig, pid);
    assert!(submit(&mut rig, None, "old_edit"));
    close_connect(&mut rig);
    delivered(&mut rig, "old_edit");
    assert!(rig.ctrl.window().active_modal().is_none());

    for stale in ["old_same", "old_edit", "old_shut", "old_fail"] {
        let old = start(&mut rig, &listener, "old");
        close_connect(&mut rig);
        let current = start(&mut rig, &listener, "new");
        rig.ctrl.modal_mut().take_focus_pending();
        reply(&mut rig, old, stale);
        assert!(
            rig.ctrl.modal().is_submitting(pid, "connect"),
            "{stale} finished the new submission"
        );
        assert_eq!(rig.ctrl.window().active_modal().unwrap().1.title, "Connect");
        assert!(!rig.ctrl.modal().focus_pending());
        assert_eq!(rig.ctrl.modal().error(), None);
        reply(&mut rig, current, "new_done");
        assert!(!rig.ctrl.modal().is_submitting(pid, "connect"));
        let modal = rig.ctrl.window().active_modal().unwrap().1;
        assert_eq!(rig.ctrl.modal().status(modal).unwrap().text, "Saved");
        close_connect(&mut rig);
    }
}

#[test]
fn covered_modal_receives_its_update_without_interfering_with_the_foreground_submission() {
    let (mut rig, listener) = async_modal_rig();
    let other = "demo.foreground";
    let open = r#"{"ok":[{"command":"open_modal","modal":{"id":"connect","title":"Connect"}}]}"#;
    let wat = build_routed_wat(&[(b"open_mdl", open)], r#"{"ok":[]}"#);
    let package = package_zip(
        other,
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
    rig.install_zip(other, &package);
    let first = start(&mut rig, &listener, "new");
    open_connect(&mut rig, other);
    assert!(submit(&mut rig, None, "pending"));
    rig.ctrl.modal_mut().take_focus_pending();
    reply(&mut rig, first, "new_done");
    assert_eq!(rig.ctrl.window().active_modal().unwrap().0, other);
    assert!(rig.ctrl.modal().is_submitting(other, "connect"));
    assert!(!rig.ctrl.modal().focus_pending());

    close_connect(&mut rig);
    let (pid, modal) = rig.ctrl.window().active_modal().unwrap();
    assert_eq!(pid, ASYNC_PLUGIN);
    assert_eq!(rig.ctrl.modal().status(modal).unwrap().text, "Saved");
}

fn dependency_modal_rig(target: &str) -> AppRig {
    use super::{HostCommand, Id, support::wasm_zip};
    use serde_json::json;

    let mut manifest = json!({
        "id": ASYNC_PLUGIN, "name": "Notes form", "version": "0.1.0",
        "api_version": iris_api::PLUGIN_API_VERSION, "protocol": 2, "abi": 2,
        "entry": "plugin.wasm", "permissions": [Capability::UiModal, Capability::UiStatus],
        "commands": [{"id":"open_mdl","title":"Open"}],
        "dependencies": [{"id":target,"min_version":"0.1.0","feature":"Notes",
            "contract":{"id":"notes.append","version":1}}]
    });
    if target != "iris.notes" {
        manifest["dependencies"][0]["github_spec"] = json!("test/notes");
    }
    let open = json!({"command":"open_modal","modal":{"id":"connect","title":"Connect"}});
    let marked = |marker: &str, command: serde_json::Value| {
        json!({"ok":[command,{"command":"set_statuses","badges":[{"id":"delivery","text":marker}]}]}).to_string()
    };
    let check = HostCommand::CheckDependency {
        request_id: Id(7),
        dependency: target.into(),
    };
    let send = HostCommand::DeliverText {
        request_id: Id(8),
        dependency: target.into(),
        text: "draft".into(),
    };
    let wat = build_routed_wat(
        &[
            (b"open_mdl", &json!({"ok":[open]}).to_string()),
            (b"checkdep", &json!({"ok":[check]}).to_string()),
            (b"sendtext", &json!({"ok":[send]}).to_string()),
            (b"availabi", &marked("checked", open.clone())),
            (b"complete", &marked("sent", open)),
            (
                b"rejected",
                &marked("stale", json!({"command":"close_modal","id":"connect"})),
            ),
        ],
        r#"{"ok":[]}"#,
    );
    let mut rig = AppRig::new("dependency-modal");
    rig.install_zip(ASYNC_PLUGIN, &wasm_zip(manifest, &wat));
    open_connect(&mut rig, ASYNC_PLUGIN);
    rig
}

fn submit_for_delivery(rig: &mut AppRig) -> super::Id {
    assert!(submit(rig, None, "sendtext"));
    let mut id = None;
    wait_until("delivery awaiting user confirmation", || {
        id = rig
            .poll(Instant::now())
            .effects
            .into_iter()
            .find_map(|effect| match effect {
                super::PluginSideEffect::ConfirmDelivery { id, .. } => Some(id),
                _ => None,
            });
        id.is_some()
    });
    id.unwrap()
}

#[test]
fn dependency_modal_current_receipts_acknowledge_their_submission() {
    let mut rig = dependency_modal_rig("iris.notes");
    assert!(submit(&mut rig, None, "checkdep"));
    delivered(&mut rig, "checked");
    assert!(!rig.ctrl.modal().is_submitting(ASYNC_PLUGIN, "connect"));
    let id = submit_for_delivery(&mut rig);
    rig.ctrl.confirm_delivery(id, true, |text| {
        assert_eq!(text, "draft");
        iris_api::v2::DeliveryOutcome::Completed
    });
    delivered(&mut rig, "sent");
    assert!(!rig.ctrl.modal().is_submitting(ASYNC_PLUGIN, "connect"));
}

#[test]
fn dependency_modal_old_delivery_cannot_close_a_reopened_submission() {
    let mut rig = dependency_modal_rig("iris.notes");
    let id = submit_for_delivery(&mut rig);
    close_connect(&mut rig);
    open_connect(&mut rig, ASYNC_PLUGIN);
    assert!(submit(&mut rig, None, "pending"));
    rig.ctrl.confirm_delivery(id, false, |_| unreachable!());
    delivered(&mut rig, "stale");
    assert!(rig.ctrl.window().active_modal().is_some());
    assert!(rig.ctrl.modal().is_submitting(ASYNC_PLUGIN, "connect"));
}

#[test]
fn dependency_modal_dismissal_does_not_expire_the_recipient_form() {
    use super::{HostCommand, support::wasm_zip};
    use serde_json::json;

    let receiver = "test.notes";
    let mut rig = dependency_modal_rig(receiver);
    let manifest = json!({
        "id":receiver,"name":"Notes","version":"0.1.0","protocol":2,"abi":2,
        "api_version":iris_api::PLUGIN_API_VERSION, "entry":"plugin.wasm",
        "permissions":[Capability::UiModal],
        "delivery_contracts":[{"id":"notes.append","version":1}],
    });
    let resolve = HostCommand::ResolveDelivery {
        delivery_id: super::Id(1),
        outcome: iris_api::v2::DeliveryOutcome::Completed,
    };
    let response = json!({"ok":[
        {"command":"open_modal","modal":{"id":"receipt","title":"Received"}}, resolve
    ]})
    .to_string();
    let wat = build_routed_wat(&[(b"receive_", &response)], r#"{"ok":[]}"#);
    rig.install_zip_dormant(receiver, &wasm_zip(manifest, &wat));
    let id = submit_for_delivery(&mut rig);
    assert_eq!(id, super::Id(1));
    close_connect(&mut rig);
    rig.ctrl.confirm_delivery(id, true, |_| unreachable!());
    delivered(&mut rig, "sent");
    let (owner, form) = rig.ctrl.window().active_modal().unwrap();
    assert_eq!(owner, receiver);
    assert_eq!(form.id, "receipt");
}
