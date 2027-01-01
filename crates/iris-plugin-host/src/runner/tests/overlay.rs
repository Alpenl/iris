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
