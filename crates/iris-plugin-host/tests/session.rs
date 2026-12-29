use iris_api::v2::{COMMAND_LIMIT, Capability, ErrorCode};
use iris_plugin_host::{
    grants::{Access, Requester, Scope},
    manifest::{ManifestIndex, Registration},
    session::Session,
};
use std::time::{Duration, Instant};

const PLUGIN: &[u8] = br#"{
  "id":"probe.mark","name":"Mark","version":"0.0.1","api_version":"0.0.9",
  "protocol":2,"abi":2,"entry":"plugin.wasm",
  "permissions":["read_state","annotations","secrets","net_http"],
  "network":{"net_public":true},
  "commands":[{"id":"probe.mark","title":"Mark"}]
}"#;
const VIEW: Scope = Scope::normal(1, 2, 3, 4);

fn setup() -> (ManifestIndex, Registration, Session) {
    let mut index = ManifestIndex::default();
    let installed = index.register(PLUGIN).unwrap();
    let session = Session::enabled(installed.clone(), VIEW);
    (index, installed, session)
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn mark() -> Access {
    Access::local(Capability::Annotations, Requester::User, 7, 1)
}

#[test]
fn delayed_bookmark_never_uses_a_replacement_button_or_grant() {
    // Replay the command emitted by the M0-6a fixtures at the host boundary.
    let script = include_str!("../../../tests/probes/plugin_ui/command.js");
    let command = script
        .split("context.commands.run(\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(include_str!("../../../tests/probes/plugin_ui/plugin.json").contains(command));
    assert!(include_str!("../../../tests/probes/plugin_ui/panel.jsx").contains(command));
    verify_bookmark(command);
}

fn verify_bookmark(command: &str) {
    assert_eq!(command, "bookmark.add");
    let (index, registration, mut session) = setup();
    let access = mark();
    assert_eq!(registration.id(), "probe.mark");
    assert!(session.is_enabled(&registration));
    assert!(matches!(
        session.bind(&index, access),
        Err(ErrorCode::Denied)
    ));
    session
        .grant(&index, Requester::User, access, later())
        .unwrap();
    let button = session.bind(&index, access).unwrap();
    assert!(!session.is_active());
    let old = session
        .begin(&index, &button, VIEW, access, later())
        .unwrap();
    assert!(session.is_active());
    session.revoke(Capability::Annotations);
    assert!(old.cancel_token().is_cancelled());
    let mut bookmarks = Vec::new();
    let mut add = || bookmarks.push(command);
    assert_eq!(
        session.execute(&index, &old, VIEW, access, &mut add),
        Err(ErrorCode::Denied)
    );

    session
        .grant(&index, Requester::User, access, later())
        .unwrap();
    assert!(matches!(
        session.begin(&index, &button, VIEW, access, later()),
        Err(ErrorCode::StaleHandle)
    ));
    assert_eq!(
        session.execute(&index, &old, VIEW, access, &mut add),
        Err(ErrorCode::StaleHandle)
    );

    for remount in [false, true] {
        let button = session.bind(&index, access).unwrap();
        let pending = session
            .begin(&index, &button, VIEW, access, later())
            .unwrap();
        if remount {
            session.reload(VIEW);
            assert!(pending.worker().is_cancelled());
        }
        session
            .grant(&index, Requester::User, access, later())
            .unwrap();
        assert!(pending.cancel_token().is_cancelled());
        assert_eq!(
            session.execute(&index, &pending, VIEW, access, &mut add),
            Err(ErrorCode::StaleHandle)
        );
    }
    // Close while a callback is in flight, with no prior explicit revoke.
    // Reopening the same registration at the same scope cannot adopt it.
    let closing = session.bind(&index, access).unwrap();
    let pending = session
        .begin(&index, &closing, VIEW, access, later())
        .unwrap();
    session.disable();
    assert!(pending.cancel_token().is_cancelled());
    assert!(pending.worker().is_cancelled());
    assert_eq!(
        session.execute(&index, &pending, VIEW, access, &mut add),
        Err(ErrorCode::Denied)
    );
    session = Session::enabled(registration, VIEW);
    session
        .grant(&index, Requester::User, access, later())
        .unwrap();
    assert!(matches!(
        session.begin(&index, &closing, VIEW, access, later()),
        Err(ErrorCode::StaleHandle)
    ));
    assert_eq!(
        session.execute(&index, &pending, VIEW, access, &mut add),
        Err(ErrorCode::StaleHandle)
    );
    let fresh = session.bind(&index, access).unwrap();
    let reply = session
        .begin(&index, &fresh, VIEW, access, later())
        .unwrap();
    session
        .execute(&index, &reply, VIEW, access, &mut add)
        .unwrap();
    assert!(
        session
            .execute(&index, &reply, VIEW, access, &mut add)
            .is_err()
    );
    assert_eq!(bookmarks, [command]);
}

#[test]
fn caller_and_origin_are_independent_and_neither_confers_consent() {
    let (index, registration, mut session) = setup();
    let tool = Requester::External {
        connection: 3,
        tool: 4,
    };
    let read = |who| Access::local(Capability::ReadState, who, 7, 1).with_source(90, 77);
    for actor in [
        Requester::Ai(1),
        Requester::Workflow(2),
        Requester::Plugin(90),
        tool,
        Requester::Page,
        Requester::Test,
    ] {
        assert_eq!(
            session.grant(&index, actor, read(Requester::User), later()),
            Err(ErrorCode::Denied)
        );
    }
    for actor in [Requester::Page, Requester::Test] {
        assert_eq!(
            session.grant(&index, Requester::User, read(actor), later()),
            Err(ErrorCode::Denied)
        );
    }
    session
        .grant(&index, Requester::User, read(Requester::User), later())
        .unwrap();
    assert!(session.bind(&index, read(tool)).is_err());
    assert!(session.bind(&index, read(Requester::Plugin(90))).is_err());
    session.revoke(Capability::ReadState);
    session
        .grant(&index, Requester::User, read(tool), later())
        .unwrap();
    assert!(!session.allows(&registration, Capability::ReadState));
    let button = session.bind(&index, read(tool)).unwrap();
    for actual in [
        read(Requester::User),
        read(Requester::External {
            connection: 3,
            tool: 5,
        }),
        read(Requester::External {
            connection: 4,
            tool: 4,
        }),
        read(tool).with_source(91, 77),
        read(tool).with_source(90, 76),
        Access::local(Capability::ReadState, tool, 7, 2).with_source(90, 77),
    ] {
        let call = session
            .begin(&index, &button, VIEW, read(tool), later())
            .unwrap();
        assert!(
            session
                .execute(&index, &call, VIEW, actual, || panic!())
                .is_err()
        );
        assert!(
            session
                .execute(&index, &call, VIEW, read(tool), || panic!())
                .is_err()
        );
    }
    let call = session
        .begin(&index, &button, VIEW, read(tool), later())
        .unwrap();
    assert_eq!(
        session.execute(&index, &call, VIEW, read(tool), || 42),
        Ok(42)
    );
}

#[test]
fn network_requires_a_separate_approved_target_and_a_single_delivery() {
    let (index, registration, mut session) = setup();
    let read = Access::local(Capability::ReadState, Requester::User, 7, 1).with_source(90, 77);
    let send = Access::local(Capability::NetHttp, Requester::User, 7, 1).with_source(90, 77);
    session
        .grant(&index, Requester::User, read, later())
        .unwrap();
    assert_eq!(
        session.grant(&index, Requester::User, send, later()),
        Err(ErrorCode::Denied)
    );
    assert_eq!(
        session.grant(&index, Requester::User, read.to_recipient(8, 100), later()),
        Err(ErrorCode::Denied)
    );
    let approved = send.to_recipient(8, 100);
    assert!(session.bind(&index, approved).is_err());
    assert!(
        session
            .grant(&index, Requester::User, approved, later())
            .is_err()
    );
    let mut sender = Session::enabled(registration, VIEW);
    sender
        .grant(&index, Requester::User, approved, later())
        .unwrap();
    let binding = sender.bind(&index, approved).unwrap();
    for changed in [send.to_recipient(9, 100), send.to_recipient(8, 101)] {
        let call = sender
            .begin(&index, &binding, VIEW, approved, later())
            .unwrap();
        assert!(
            sender
                .execute(&index, &call, VIEW, changed, || panic!())
                .is_err()
        );
    }
    let call = sender
        .begin(&index, &binding, VIEW, approved, later())
        .unwrap();
    assert!(
        sender
            .begin(&index, &binding, VIEW, approved, later())
            .is_err()
    );
    assert_eq!(
        sender.execute(&index, &call, VIEW, approved, || Err::<(), _>("unknown")),
        Ok(Err("unknown"))
    );
    assert!(
        sender
            .begin(&index, &binding, VIEW, approved, later())
            .is_err()
    );
    assert!(session.bind(&index, read).is_ok());
}

#[test]
fn timeout_and_full_queue_never_start_extra_workers() {
    let (index, registration, mut session) = setup();
    assert_eq!(
        session.grant(&index, Requester::User, mark(), Instant::now()),
        Err(ErrorCode::Denied)
    );
    assert!(!session.allows(&registration, Capability::Annotations));
    session
        .grant(&index, Requester::User, mark(), later())
        .unwrap();
    let binding = session.bind(&index, mark()).unwrap();
    assert!(matches!(
        session.begin(&index, &binding, VIEW, mark(), Instant::now()),
        Err(ErrorCode::Timeout)
    ));
    assert!(!session.is_active());
    let mut queue = Vec::new();
    for i in 0..COMMAND_LIMIT {
        let call = session
            .begin(&index, &binding, VIEW, mark(), later())
            .unwrap();
        assert_eq!(call.starts_worker(), i == 0);
        queue.push(call);
    }
    assert!(matches!(
        session.begin(&index, &binding, VIEW, mark(), later()),
        Err(ErrorCode::Backpressure)
    ));
    assert!(session.cancel(&queue[0]));
    assert!(!session.cancel(&queue[0]));
    assert_eq!(
        session.execute(&index, &queue[0], VIEW, mark(), || panic!()),
        Err(ErrorCode::Cancelled)
    );
    let fresh = session
        .begin(&index, &binding, VIEW, mark(), later())
        .unwrap();
    assert!(queue[0].worker().same_token(fresh.worker()));
    drop(session);
    assert!(queue.iter().all(|call| call.cancel_token().is_cancelled()));
    assert!(fresh.worker().is_cancelled() && fresh.cancel_token().is_cancelled());
}

#[test]
fn late_worker_exit_and_failure_do_not_stop_the_replacement_or_another_view() {
    let (index, installed, mut a) = setup();
    let other = Scope::normal(1, 2, 8, 4);
    let mut b = Session::enabled(installed.clone(), other);
    let start = |session: &mut Session, view| {
        session
            .grant(&index, Requester::User, mark(), later())
            .unwrap();
        let button = session.bind(&index, mark()).unwrap();
        session
            .begin(&index, &button, view, mark(), later())
            .unwrap()
    };
    let old = start(&mut a, VIEW);
    let unaffected = start(&mut b, other);
    a.reload(VIEW);
    let current = start(&mut a, VIEW);
    assert!(current.starts_worker());
    assert!(!a.fault(old.worker()));
    assert!(!a.fault(unaffected.worker()));
    assert!(!a.cancel(&unaffected));
    assert!(a.is_active());
    assert!(a.fault(current.worker()));
    assert!(current.cancel_token().is_cancelled());
    a.reload(VIEW);
    assert!(!a.is_enabled(&installed));
    assert!(
        a.execute(&index, &current, VIEW, mark(), || panic!())
            .is_err()
    );
    assert_eq!(
        b.execute(&index, &unaffected, other, mark(), || true),
        Ok(true)
    );
    b.disable();
    b.reload(other);
    assert!(unaffected.worker().is_cancelled());
    assert!(!b.is_enabled(&installed));

    let mut crashed = Session::enabled(installed.clone(), VIEW);
    let outstanding = start(&mut crashed, VIEW);
    outstanding.worker().cancel();
    crashed.expire();
    assert!(outstanding.cancel_token().is_cancelled());
    assert!(!crashed.is_enabled(&installed));
}

#[test]
fn profile_window_view_media_and_installation_must_still_match_at_delivery() {
    let (mut index, installed, mut session) = setup();
    for mode in [Scope::Private, Scope::Safe] {
        let mut blocked = Session::enabled(installed.clone(), mode);
        assert!(!blocked.is_enabled(&installed));
        assert_eq!(
            blocked.grant(&index, Requester::User, mark(), later()),
            Err(ErrorCode::Denied)
        );
    }
    let undeclared = Access::local(Capability::ReadLocalFiles, Requester::User, 7, 1);
    assert_eq!(
        session.grant(&index, Requester::User, undeclared, later()),
        Err(ErrorCode::Denied)
    );
    session
        .grant(&index, Requester::User, mark(), later())
        .unwrap();
    let button = session.bind(&index, mark()).unwrap();
    for scope in [
        Scope::normal(9, 2, 3, 4),
        Scope::normal(1, 9, 3, 4),
        Scope::normal(1, 2, 9, 4),
        Scope::normal(1, 2, 3, 9),
        Scope::Private,
        Scope::Safe,
    ] {
        let pending = session
            .begin(&index, &button, VIEW, mark(), later())
            .unwrap();
        assert_eq!(
            session.execute(&index, &pending, scope, mark(), || panic!()),
            Err(ErrorCode::StaleHandle)
        );
        assert!(pending.cancel_token().is_cancelled());
    }
    let pending = session
        .begin(&index, &button, VIEW, mark(), later())
        .unwrap();
    assert!(index.remove(&installed));
    let fresh = index.register(PLUGIN).unwrap();
    assert!(!session.is_enabled(&fresh));
    assert_eq!(
        session.execute(&index, &pending, VIEW, mark(), || panic!()),
        Err(ErrorCode::StaleHandle)
    );
    assert!(
        session
            .begin(&index, &button, VIEW, mark(), later())
            .is_err()
    );
    let mut replacement = Session::enabled(fresh, VIEW);
    replacement
        .grant(&index, Requester::User, mark(), later())
        .unwrap();
    assert!(
        replacement
            .begin(&index, &button, VIEW, mark(), later())
            .is_err()
    );
}

#[test]
fn revoking_one_capability_preserves_unrelated_inflight_work() {
    let (index, _, mut session) = setup();
    let read = Access::local(Capability::ReadState, Requester::User, 7, 1);
    let mut begin = |access| {
        session
            .grant(&index, Requester::User, access, later())
            .unwrap();
        let button = session.bind(&index, access).unwrap();
        session
            .begin(&index, &button, VIEW, access, later())
            .unwrap()
    };
    let mark_call = begin(mark());
    let read_call = begin(read);
    session.revoke(Capability::Annotations);
    assert!(mark_call.cancel_token().is_cancelled());
    assert!(!read_call.cancel_token().is_cancelled());
    assert_eq!(session.execute(&index, &read_call, VIEW, read, || 7), Ok(7));
}

#[test]
fn changing_an_approved_object_retires_its_old_revision_and_limits_the_deadline() {
    let (index, _, mut session) = setup();
    let expires = later();
    session
        .grant(&index, Requester::User, mark(), expires)
        .unwrap();
    let button = session.bind(&index, mark()).unwrap();
    let delayed = session
        .begin(
            &index,
            &button,
            VIEW,
            mark(),
            expires + Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(delayed.deadline().instant(), expires);
    let changed = Access::local(Capability::Annotations, Requester::User, 7, 2);
    session
        .grant(&index, Requester::User, changed, later())
        .unwrap();
    assert!(delayed.cancel_token().is_cancelled());
    assert!(session.bind(&index, mark()).is_err());
    assert!(session.bind(&index, changed).is_ok());
    assert!(
        session
            .execute(&index, &delayed, VIEW, changed, || panic!())
            .is_err()
    );
}
