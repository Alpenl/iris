//! An installed package can request just the named host panel. Opening the
//! panel is a separate user decision from reading or controlling playback.
use super::*;
use crate::{manifest::parse_manifest, runtime::Runtime};

const DECLARATION: &[u8] = br#"{
    "id":"demo.notifications","name":"Panels","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm",
    "permissions":["ui_dock_panel","read_state","control_playback","notifications"],
    "subscribe_events":["dock_panel","text_area"],
    "commands":[{"id":"study","title":"Study"},{"id":"next_highlight","title":"Next"},
                {"id":"unrelated","title":"Other"}],
    "dock_panels":[{"id":"study","title":"Study"},{"id":"next_highlight","title":"Next"},
                   {"id":"unpaired","title":"Other"}]
}"#;
const OPEN: &[u8] = br#"{"ok":[{"command":"open_dock_panel","panel_id":"study"}]}"#;
const MODE: Mode = Mode::DockPanel {
    media: 4,
    revision: 5,
};

fn panel() -> Access {
    Access::local(Capability::UiDockPanel, Requester::User, 4, 5)
}

fn authorized(f: &Fixture) -> (Session, Binding) {
    let mut session = Session::enabled(f.owner.clone(), WINDOW);
    session
        .grant(
            &f.index,
            Requester::User,
            panel(),
            Instant::now() + MAX_TIME,
        )
        .unwrap();
    let grant = session.bind(&f.index, panel()).unwrap();
    (session, grant)
}

fn command<'a>(f: &'a Fixture, binding: &'a Binding) -> Command<'a> {
    Command {
        owner: &f.owner,
        id: "study",
        binding,
        scope: WINDOW,
        access: panel(),
        deadline: Instant::now() + MAX_TIME,
        mode: MODE,
    }
}

fn send(f: &Fixture, runner: &mut Runner, session: &mut Session, grant: &Binding) -> Pending {
    runner
        .submit(&f.index, session, f.installation.clone(), command(f, grant))
        .unwrap()
}

#[test]
fn a_declared_panel_alone_is_not_an_activation_command() {
    let mut manifest = parse_manifest(DECLARATION).unwrap();
    assert!(declares_panel(&manifest, "study"));
    assert!(declares_panel(&manifest, "next_highlight"));
    assert!(!declares_panel(&manifest, "unpaired"));
    assert!(!declares_panel(&manifest, "unrelated"));
    manifest.settings_command_id = Some("study".into());
    assert!(!declares_panel(&manifest, "study"));
    manifest.settings_command_id = None;
    manifest.commands.retain(|c| c.id == "unrelated");
    assert!(manifest.validate_extended().is_ok());
    assert!(!declares_panel(&manifest, "study"));
    manifest.commands.clear();
    assert!(manifest.validate_extended().is_ok());
    assert!(!declares_panel(&manifest, "study"));
}

#[test]
fn an_installed_panel_requires_the_users_exact_media_decision() {
    let f = Fixture::with_manifest(test_module(OPEN), DECLARATION);
    let mut runner = Runner::default();
    let (mut session, grant) = authorized(&f);
    assert!(Runner::supports(MODE, panel()));
    for denied in [
        Access::local(Capability::ReadState, Requester::User, 4, 5),
        Access::local(Capability::UiDockPanel, Requester::Plugin(1), 4, 5),
        Access::local(Capability::UiDockPanel, Requester::User, 4, 6),
        panel().with_source(4, 5),
    ] {
        assert!(!Runner::supports(MODE, denied));
    }
    // Same installation, window and user, but only a notification grant.
    let (mut notices, notice) = f.session(WINDOW);
    assert!(matches!(
        runner.submit(
            &f.index,
            &mut notices,
            f.installation.clone(),
            command(&f, &notice),
        ),
        Err(ErrorCode::Denied)
    ));
    assert!(!notices.is_active());
    for request in [
        Command {
            id: "unpaired",
            ..command(&f, &grant)
        },
        Command {
            id: "unrelated",
            ..command(&f, &grant)
        },
        Command {
            scope: SIBLING,
            ..command(&f, &grant)
        },
        Command {
            mode: Mode::PreviewNotifications,
            ..command(&f, &grant)
        },
    ] {
        assert!(
            runner
                .submit(&f.index, &mut session, f.installation.clone(), request)
                .is_err()
        );
    }
    // Even a live grant for a different resource in this very session must fail.
    let other = Access::local(Capability::UiDockPanel, Requester::User, 8, 5);
    session
        .grant(&f.index, Requester::User, other, Instant::now() + MAX_TIME)
        .unwrap();
    let foreign = session.bind(&f.index, other).unwrap();
    let request = Command {
        access: other,
        mode: Mode::DockPanel {
            media: 8,
            revision: 5,
        },
        ..command(&f, &foreign)
    };
    assert!(
        runner
            .submit(&f.index, &mut session, f.installation.clone(), request)
            .is_err()
    );
    assert!(runner.lanes.is_empty());
    assert!(!session.is_active());
}

#[test]
fn an_injected_transport_cannot_request_a_dock_panel() {
    let mut index = ManifestIndex::default();
    let owner = index.register(DECLARATION).unwrap();
    let mut control = Runtime::enabled(owner, WINDOW);
    let deadline = Instant::now() + MAX_TIME;
    let grant = control
        .grant(&index, Requester::User, panel(), deadline)
        .unwrap();
    assert!(matches!(
        control.command(&index, "study", &grant, WINDOW, panel(), deadline),
        Err(ErrorCode::Denied)
    ));
    assert!(!control.session().is_active());
}

#[test]
fn a_single_signed_panel_receipt_leaves_no_guest_or_playback_grant() {
    use iris_api::v2::{Generation, HostEvent, Id};
    let event = HostEvent::<()>::Window {
        window: Id(2),
        generation: Generation {
            context: Id(3),
            media: Id(4),
            seek: Id(0),
        },
        body: Box::new(HostEvent::Command {
            id: "study".into(),
            snapshot: None,
        }),
    };
    let expected = iris_base::bounded_json::encode(&event, 1024).unwrap();
    let f = Fixture::with_manifest(
        crate::wasm::test_exchange(Some(&expected), OPEN),
        DECLARATION,
    );
    let mut runner = Runner::default();
    let (mut session, grant) = authorized(&f);
    let ready = receive_after(send(&f, &mut runner, &mut session, &grant), || {}).unwrap();
    let opened = ready.finish(
        &f.index,
        &mut session,
        &f.installation.1,
        WINDOW,
        panel(),
        |commands| matches!(commands, [HostCommand::OpenDockPanel { panel_id }] if panel_id == "study"),
    ).unwrap();
    assert!(opened);
    eventually(|| runner.lanes.iter().all(Lane::finished));
    assert!(session.holds(&f.index, panel(), &grant));
    for cap in [
        Capability::ReadState,
        Capability::ControlPlayback,
        Capability::Notifications,
    ] {
        assert!(
            session
                .bind(&f.index, Access::local(cap, Requester::User, 4, 5))
                .is_err()
        );
    }
    runner.shutdown().unwrap();
}

#[test]
fn a_second_declared_panel_or_any_extra_effect_rejects_the_entire_reply() {
    for reply in [
        br#"{"ok":[]}"#.as_slice(),
        br#"{"ok":[{"command":"open_dock_panel","panel_id":"next_highlight"}]}"#,
        br#"{"ok":[{"command":"open_dock_panel","panel_id":"study"},{"command":"open_dock_panel","panel_id":"study"}]}"#,
        br#"{"ok":[{"command":"open_dock_panel","panel_id":"study"},{"command":"show_toast","message":"extra"}]}"#,
    ] {
        let f = Fixture::with_manifest(test_module(reply), DECLARATION);
        let mut runner = Runner::default();
        let (mut session, grant) = authorized(&f);
        let ready = wait(send(&f, &mut runner, &mut session, &grant)).unwrap();
        let result = ready.finish(
            &f.index,
            &mut session,
            &f.installation.1,
            WINDOW,
            panel(),
            |_| panic!("unexpected guest effect reached the UI"),
        );
        assert!(matches!(result, Err(ErrorCode::Denied)));
        runner.shutdown().unwrap();
    }
}

#[test]
fn delayed_panel_replies_cannot_follow_media_changes_or_revocation() {
    let f = Fixture::with_manifest(test_module(OPEN), DECLARATION);
    let mut runner = Runner::default();
    let (mut session, grant) = authorized(&f);
    let ready = receive_after(send(&f, &mut runner, &mut session, &grant), || {}).unwrap();
    let next = Scope::normal(1, 2, 3, 9);
    assert!(
        ready
            .finish(
                &f.index,
                &mut session,
                &f.installation.1,
                next,
                panel(),
                |_| panic!("a stale panel opened for a different item")
            )
            .is_err()
    );
    let pending = send(&f, &mut runner, &mut session, &grant);
    let reply = receive_after(pending, || session.revoke(Capability::UiDockPanel));
    assert!(matches!(reply, Err(ErrorCode::Cancelled)));
    runner.shutdown().unwrap();
}
