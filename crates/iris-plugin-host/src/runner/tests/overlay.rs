//! Only the reviewed layer can leave the runner. Guest code, permissions and
//! mutable mode state stay with this exact installation and window activation.
use super::*;
use crate::runtime::Runtime;

const DECLARATION: &[u8] = br#"{
    "id":"demo.notifications","name":"Grid","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","settings_command_id":"prefs",
    "permissions":["ui_overlay","notifications","ui_status","ui_sidebar"],
    "commands":[{"id":"draw","title":"Draw"},{"id":"prefs","title":"Preferences"}]
}"#;

const DRAW: &[u8] = br#"{"ok":[{"command":"set_overlay","nodes":[{"kind":"grid","cols":4,"rows":2}]},{"command":"show_toast","message":"drawn"},{"command":"set_statuses","badges":[]}]}"#;

fn pending(f: &Fixture, runner: &mut Runner, session: &mut Session, grant: &Binding) -> Pending {
    let (mode, access) = Mode::overlay(WINDOW).unwrap();
    runner
        .submit(
            &f.index,
            session,
            f.installation.clone(),
            Command {
                owner: &f.owner,
                id: "draw",
                binding: grant,
                scope: WINDOW,
                access,
                deadline: Instant::now() + MAX_TIME,
                mode,
            },
        )
        .unwrap()
}

#[test]
fn overlay_grant_is_local_to_the_exact_media_and_view_and_cannot_open_settings() {
    let f = Fixture::with_manifest(test_module(DRAW), DECLARATION);
    let (mode, access) = Mode::overlay(WINDOW).unwrap();
    assert!(Runner::supports(mode, access));
    for scope in [
        Scope::Safe,
        Scope::Private,
        Scope::normal(1, 2, 0, 4),
        Scope::normal(1, 2, 3, 0),
        Scope::normal(0, 2, 3, 4),
    ] {
        assert!(Mode::overlay(scope).is_none());
    }
    for bad in [
        Access::local(Capability::UiOverlay, Requester::User, 4, 9),
        Access::local(Capability::UiOverlay, Requester::User, 9, 3),
        Access::local(Capability::UiOverlay, Requester::Plugin(9), 4, 3),
        access.with_source(1, 1),
        access.to_recipient(1, 1),
    ] {
        assert!(!Runner::supports(mode, bad));
    }
    let mut control = Runtime::enabled(f.owner.clone(), WINDOW);
    let deadline = Instant::now() + MAX_TIME;
    let grant = control
        .grant(&f.index, Requester::User, access, deadline)
        .unwrap();
    assert!(matches!(
        control.command(&f.index, "draw", &grant, WINDOW, access, deadline),
        Err(ErrorCode::Denied)
    ));
    let mut runner = Runner::default();
    control.with_session(&f.index, |s| {
        for (id, scope, mode) in [
            ("prefs", WINDOW, mode),
            ("draw", SIBLING, mode),
            ("draw", Scope::normal(1, 2, 3, 5), mode),
            ("draw", Scope::normal(1, 2, 9, 4), mode),
            ("draw", WINDOW, Mode::PreviewNotifications)
        ] {
            assert!(runner.submit(&f.index, s, f.installation.clone(), Command {
                owner: &f.owner, id, binding: &grant, scope, access, deadline, mode,
            }).is_err());
        }
        assert!(!s.is_active() && runner.lanes.is_empty());
        let ready = receive_after(pending(&f, &mut runner, s, &grant), || {}).unwrap();
        ready.finish(&f.index, s, &f.installation.1, WINDOW, access, |commands| {
            assert!(matches!(commands, [HostCommand::SetOverlay { nodes }] if matches!(nodes.as_slice(),
                [OverlayNode::Grid{cols:4, rows:2, ..}])));
        }).unwrap();
        for capability in [Capability::Notifications, Capability::UiSidebar, Capability::UiStatus] {
            assert!(!s.allows(&f.owner, capability));
        }
        let late = receive_after(pending(&f, &mut runner, s, &grant), || {}).unwrap();
        assert!(late.finish(&f.index, s, &f.installation.1, SIBLING, access, |_| panic!()).is_err());
        let queued = pending(&f, &mut runner, s, &grant);
        assert!(matches!(receive_after(queued, || s.revoke(Capability::UiOverlay)), Err(ErrorCode::Cancelled)));
    });
    eventually(|| runner.lanes.iter().all(Lane::finished));
    runner.shutdown().unwrap();
}

#[test]
fn overlay_commands_refuse_non_passive_effects_and_malformed_geometry_atomically() {
    for reply in [
        br#"{"ok":[{"command":"set_overlay"},{"command":"focus_sidebar","open":true}]}"#.as_slice(),
        br#"{"ok":[{"command":"set_overlay"},{"command":"set_overlay"}]}"#,
        br#"{"ok":[{"command":"set_overlay"},{"command":"open_dock_panel","panel_id":"notes"}]}"#,
        br#"{"ok":[{"command":"set_overlay","nodes":[{"kind":"grid","rows":33,"cols":3}]}]}"#,
        TOAST,
    ] {
        let f = Fixture::with_manifest(test_module(reply), DECLARATION);
        let (_, access) = Mode::overlay(WINDOW).unwrap();
        let mut runner = Runner::default();
        let mut session = Session::enabled(f.owner.clone(), WINDOW);
        session
            .grant(&f.index, Requester::User, access, Instant::now() + MAX_TIME)
            .unwrap();
        let grant = session.bind(&f.index, access).unwrap();
        let ready = wait(pending(&f, &mut runner, &mut session, &grant)).unwrap();
        assert!(
            ready
                .finish(
                    &f.index,
                    &mut session,
                    &f.installation.1,
                    WINDOW,
                    access,
                    |_| panic!("invalid overlay reached the UI")
                )
                .is_err()
        );
        runner.shutdown().unwrap();
    }
}

const TOGGLE_DECLARATION: &[u8] = br#"{
    "id":"demo.notifications","name":"Grid","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","settings_command_id":"prefs",
    "permissions":["ui_overlay","notifications","ui_status","ui_sidebar"],
    "commands":[
        {"id":"draw","title":"Draw"},
        {"id":"notify_ctrl","title":"Notify"},
        {"id":"clear_overlay_nodes","title":"Clear"},
        {"id":"prefs","title":"Preferences"}
    ]
}"#;

fn overlay_toggle_module() -> Vec<u8> {
    use iris_api::v2::{Generation, HostEvent, Id, MESSAGE_LIMIT, pack};
    use iris_base::bounded_json;
    use std::fmt::Write;

    let esc = |bytes: &[u8]| {
        let mut s = String::new();
        for b in bytes {
            write!(s, "\\{b:02x}").unwrap();
        }
        s
    };
    let event_len = |id: &str| {
        bounded_json::encode(
            &HostEvent::<()>::Window {
                window: Id(1),
                generation: Generation {
                    media: Id(4),
                    context: Id(3),
                    ..Generation::default()
                },
                body: Box::new(HostEvent::Command {
                    id: id.into(),
                    snapshot: None,
                }),
            },
            MESSAGE_LIMIT,
        )
        .unwrap()
        .len() as i32
    };
    let draw_len = event_len("draw");
    let notify_len = event_len("notify_ctrl");
    let clear = br#"{"ok":[{"command":"set_overlay","nodes":[]}]}"#;
    let draw_val = pack(131072, DRAW.len() as u32);
    let toast_val = pack(132096, TOAST.len() as u32);
    let clear_val = pack(133120, clear.len() as u32);
    wat::parse_str(format!(
        r#"(module
          (memory (export "memory") 3)
          (data (i32.const 131072) "{draw}")
          (data (i32.const 132096) "{toast}")
          (data (i32.const 133120) "{clear}")
          (func (export "iris_abi_version") (result i32) i32.const 2)
          (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
          (func (export "iris_dealloc") (param i32 i32))
          (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
            local.get $len i32.const {draw_len} i32.eq if i64.const {draw_val} return end
            local.get $len i32.const {notify_len} i32.eq if i64.const {toast_val} return end
            i64.const {clear_val}))"#,
        draw = esc(DRAW),
        toast = esc(TOAST),
        clear = esc(clear),
    ))
    .unwrap()
}

#[test]
fn clearing_overlay_resets_keep_alive_so_idle_lane_can_be_reaped() {
    let f = Fixture::with_manifest(overlay_toggle_module(), TOGGLE_DECLARATION);
    let (overlay_mode, overlay_access) = Mode::overlay(WINDOW).unwrap();
    let notify_access = access();
    let deadline = Instant::now() + MAX_TIME;
    let mut session = Session::enabled(f.owner.clone(), WINDOW);
    session
        .grant(&f.index, Requester::User, overlay_access, deadline)
        .unwrap();
    session
        .grant(&f.index, Requester::User, notify_access, deadline)
        .unwrap();
    let overlay_grant = session.bind(&f.index, overlay_access).unwrap();
    let notify_grant = session.bind(&f.index, notify_access).unwrap();

    let mut runner = Runner::default();
    // Turn 0: visible overlay sets keep_alive = true.
    let ready = wait(pending(&f, &mut runner, &mut session, &overlay_grant)).unwrap();
    ready
        .finish(
            &f.index,
            &mut session,
            &f.installation.1,
            WINDOW,
            overlay_access,
            |cmds| {
                assert!(matches!(cmds, [HostCommand::SetOverlay { nodes }] if !nodes.is_empty()));
            },
        )
        .unwrap();
    assert_eq!(runner.lanes.len(), 1);
    assert!(
        runner.lanes[0].keep_alive(),
        "visible overlay must keep lane alive"
    );

    // Turn 1 (control): non-overlay command on same session preserves keep_alive = true.
    let notify_ready = wait(
        runner
            .submit(
                &f.index,
                &mut session,
                f.installation.clone(),
                Command {
                    owner: &f.owner,
                    id: "notify_ctrl",
                    binding: &notify_grant,
                    scope: WINDOW,
                    access: notify_access,
                    deadline,
                    mode: Mode::PreviewNotifications,
                },
            )
            .unwrap(),
    )
    .unwrap();
    notify_ready
        .finish(
            &f.index,
            &mut session,
            &f.installation.1,
            WINDOW,
            notify_access,
            |_| (),
        )
        .unwrap();
    assert!(
        runner.lanes[0].keep_alive(),
        "non-overlay command must not clear visible overlay keep_alive"
    );

    // Turn 2: empty overlay resets keep_alive = false so idle reaping reclaims the slot.
    let clear_ready = wait(
        runner
            .submit(
                &f.index,
                &mut session,
                f.installation.clone(),
                Command {
                    owner: &f.owner,
                    id: "clear_overlay_nodes",
                    binding: &overlay_grant,
                    scope: WINDOW,
                    access: overlay_access,
                    deadline,
                    mode: overlay_mode,
                },
            )
            .unwrap(),
    )
    .unwrap();
    clear_ready
        .finish(
            &f.index,
            &mut session,
            &f.installation.1,
            WINDOW,
            overlay_access,
            |cmds| {
                assert!(matches!(cmds, [HostCommand::SetOverlay { nodes }] if nodes.is_empty()));
            },
        )
        .unwrap();
    assert!(
        !runner.lanes[0].keep_alive(),
        "empty overlay must reset keep_alive to false"
    );

    runner.lanes[0].expire_idle_for_test();
    eventually(|| runner.lanes.iter().all(Lane::finished));
    runner.reap_lanes();
    assert!(
        runner.lanes.is_empty(),
        "cleared overlay lane must be reaped after idle timeout"
    );
    runner.shutdown().unwrap();
}
