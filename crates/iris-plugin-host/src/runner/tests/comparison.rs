//! Drive the signed offline installation and the same isolated lane as the
//! desktop. This publisher is deliberately unrelated to any official ID.
use super::*;
use crate::{
    HostSupport,
    culling::{Contribution, Folder, Use},
};
use iris_core::library::{ContentId, ContentRevision, MediaKey, ProfileId};

const DECLARATION: &[u8] = br#"{
    "id":"demo.notifications","name":"Photo review","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["ui_modal","annotations","notifications"],
    "commands":[{"id":"photo_compare","title":"Compare photos"},{"id":"settings","title":"Settings"}]
}"#;
const REQUEST: &[u8] =
    br#"{"ok":[{"command":"open_modal","modal":{"id":"photo_compare","title":"Photos"}}]}"#;

fn folder() -> Folder {
    Folder {
        scope: WINDOW,
        source: 7,
        revision: 11,
        left: MediaKey {
            profile: ProfileId(1),
            content: ContentId(8),
            revision: ContentRevision(5),
        },
    }
}

fn authorized(f: &Fixture) -> (Session, Binding) {
    let access = folder().access(Use::Compare);
    let mut session = Session::enabled(f.owner.clone(), WINDOW);
    session
        .grant(&f.index, Requester::User, access, Instant::now() + MAX_TIME)
        .unwrap();
    let grant = session.bind(&f.index, access).unwrap();
    (session, grant)
}

fn command<'a>(f: &'a Fixture, binding: &'a Binding) -> Command<'a> {
    Command {
        owner: &f.owner,
        id: PHOTO_COMPARE,
        binding,
        scope: WINDOW,
        access: folder().access(Use::Compare),
        deadline: Instant::now() + MAX_TIME,
        mode: Mode::comparison(folder()),
    }
}

fn run(f: &Fixture, runner: &mut Runner, session: &mut Session, grant: &Binding) -> Ready {
    wait(
        runner
            .submit(&f.index, session, f.installation.clone(), command(f, grant))
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn a_slow_comparison_consumer_drops_revoked_requests_before_panel_work() {
    let f = Fixture::with_manifest(test_module(REQUEST), DECLARATION);
    let mut runner = Runner::default();
    let (mut session, grant) = authorized(&f);
    let sent = runner
        .submit(
            &f.index,
            &mut session,
            f.installation.clone(),
            command(&f, &grant),
        )
        .unwrap();
    let reply = receive_after(sent, || session.revoke(Capability::UiModal));
    assert!(matches!(reply, Err(ErrorCode::Cancelled)));
    runner.shutdown().unwrap();
}

#[test]
fn signed_command_requires_folder_grant_and_never_grants_annotations() {
    let f = Fixture::with_manifest(test_module(REQUEST), DECLARATION);
    let mut runner = Runner::default();
    let (mut session, grant) = authorized(&f);
    let access = folder().access(Use::Compare);
    let mode = Mode::comparison(folder());
    assert!(Runner::supports(mode, access));
    for denied in [
        folder().access(Use::Marks),
        Access::local(Capability::UiModal, Requester::User, 7, 12),
        Access::local(Capability::UiModal, Requester::Plugin(7), 7, 11),
        Access::local(Capability::UiModal, Requester::User, 7, 11).with_source(7, 11),
    ] {
        assert!(!Runner::supports(mode, denied));
    }
    for request in [
        Command {
            id: "settings",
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
    let mut untrusted = f.installation.clone();
    untrusted.2 = LocalTrust::default();
    assert!(
        runner
            .submit(&f.index, &mut session, untrusted, command(&f, &grant))
            .is_err()
    );
    assert!(runner.lanes.is_empty());
    assert!(!session.is_active());

    let ready = run(&f, &mut runner, &mut session, &grant);
    let opened = ready.finish(&f.index, &mut session, &f.installation.1, WINDOW, access,
        |commands| matches!(commands, [HostCommand::OpenModal {modal}] if modal.id==PHOTO_COMPARE)).unwrap();
    assert!(opened);
    let host = HostSupport {
        wasm: Runner::supports(mode, access),
        capabilities: &[Capability::UiModal, Capability::Annotations],
    };
    let contribution =
        Contribution::bind(&f.index, &session, host, &f.owner, PHOTO_COMPARE, folder()).unwrap();
    let sessions = std::slice::from_mut(&mut session);
    let permit = contribution
        .start(&f.index, sessions, folder(), Use::Compare)
        .unwrap();
    assert!(permit.active());
    assert!(
        contribution
            .start(&f.index, sessions, folder(), Use::Marks)
            .is_err()
    );
    let late = run(&f, &mut runner, &mut session, &grant);
    session.revoke(Capability::UiModal);
    assert!(!permit.active());
    assert!(
        late.finish(
            &f.index,
            &mut session,
            &f.installation.1,
            WINDOW,
            access,
            |_| panic!("a revoked result opened the panel")
        )
        .is_err()
    );
    runner.shutdown().unwrap();
}

#[test]
fn an_unrelated_modal_or_an_additional_effect_cannot_start_the_panel() {
    for response in [
        br#"{"ok":[{"command":"open_modal","modal":{"id":"settings","title":"Settings"}}]}"#.as_slice(),
        br#"{"ok":[{"command":"open_modal","modal":{"id":"photo_compare","title":"Photos"}},{"command":"show_toast","message":"extra"}]}"#.as_slice(),
    ] {
        let f = Fixture::with_manifest(test_module(response), DECLARATION);
        let (mut session, grant) = authorized(&f);
        let mut runner = Runner::default();
        let ready = run(&f, &mut runner, &mut session, &grant);
        assert!(matches!(ready.finish(&f.index, &mut session, &f.installation.1, WINDOW,
            folder().access(Use::Compare), |_| panic!("unreviewed command reached the UI")),
            Err(ErrorCode::Denied)));
        runner.shutdown().unwrap();
    }
}
