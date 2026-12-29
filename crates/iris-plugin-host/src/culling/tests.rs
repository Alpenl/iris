use super::*;
use iris_core::library::{ContentId, ContentRevision, ProfileId};
use std::time::{Duration, Instant};

mod offline;

const PACKAGE: &[u8] = br#"{
    "id":"probe.photos", "name":"Photos", "version":"0.0.1", "api_version":"0.0.9",
    "protocol":2, "abi":2, "entry":"plugin.wasm",
    "permissions":["ui_modal","annotations"],
    "commands":[{"id":"compare","title":"Compare"}]
}"#;
const SCOPE: Scope = Scope::normal(1, 2, 3, 4);
const HOST: HostSupport<'static> = HostSupport {
    wasm: true,
    capabilities: &[Capability::UiModal, Capability::Annotations],
};

#[test]
fn a_missing_executor_or_a_filmstrip_preset_cannot_run_a_comparison() {
    const STATIC: &[u8] = br#"{
        "id":"probe.photos", "name":"Photos", "version":"0.0.1", "api_version":"0.0.9",
        "protocol":2, "abi":2, "entry":null,
        "preset":{"name":"Photos","layout":{"photo_filmstrip":true}},
        "permissions":["ui_modal","annotations"],
        "commands":[{"id":"photo_compare","title":"Compare"}]
    }"#;
    for (declaration, support, command) in [
        (
            PACKAGE,
            HostSupport {
                wasm: false,
                ..HOST
            },
            "compare",
        ),
        (STATIC, HOST, "photo_compare"),
    ] {
        let mut index = ManifestIndex::default();
        let owner = index.register(declaration).unwrap();
        let mut session = Session::enabled(owner.clone(), SCOPE);
        grant(&index, &mut session, Use::Compare);
        grant(&index, &mut session, Use::Marks);
        assert!(matches!(
            Contribution::bind(&index, &session, support, &owner, command, folder()),
            Err(ErrorCode::Unsupported)
        ));
        assert!(!session.is_active());
    }
}

fn folder() -> Folder {
    Folder {
        scope: SCOPE,
        source: 7,
        revision: 5,
        left: MediaKey {
            profile: ProfileId(1),
            content: ContentId(4),
            revision: ContentRevision(2),
        },
    }
}

fn grant(index: &ManifestIndex, session: &mut Session, op: Use) {
    session
        .grant(
            index,
            Requester::User,
            folder().access(op),
            Instant::now() + Duration::from_secs(120),
        )
        .unwrap();
}

#[test]
fn an_unrelated_installation_or_wrong_window_cannot_take_over() {
    let mut index = ManifestIndex::default();
    let owner = index.register(PACKAGE).unwrap();
    let other = ManifestIndex::default().register(PACKAGE).unwrap();
    let mut session = Session::enabled(owner.clone(), SCOPE);
    assert!(Contribution::bind(&index, &session, HOST, &owner, "compare", folder()).is_err());
    grant(&index, &mut session, Use::Compare);
    for (support, handle, id) in [
        (HostSupport::default(), &owner, "compare"),
        (HOST, &other, "compare"),
        (HOST, &owner, "undeclared"),
    ] {
        assert!(Contribution::bind(&index, &session, support, handle, id, folder()).is_err());
    }
    let entry = Contribution::bind(&index, &session, HOST, &owner, "compare", folder()).unwrap();
    let foreign = Folder {
        scope: Scope::normal(1, 9, 3, 4),
        ..folder()
    };
    let stale = Contribution::bind(&index, &session, HOST, &owner, "compare", foreign).unwrap();
    let sessions = std::slice::from_mut(&mut session);
    assert!(
        stale
            .start(&index, sessions, foreign, Use::Compare)
            .is_err()
    );
    for scope in [
        Scope::Safe,
        Scope::Private,
        Scope::normal(1, 9, 3, 4),
        Scope::normal(1, 2, 8, 4),
        Scope::normal(1, 2, 3, 8),
    ] {
        assert!(
            entry
                .start(&index, sessions, Folder { scope, ..folder() }, Use::Compare)
                .is_err()
        );
    }
    assert!(
        entry
            .start(
                &index,
                sessions,
                Folder {
                    revision: 6,
                    ..folder()
                },
                Use::Compare
            )
            .is_err()
    );
    assert!(entry.start(&index, sessions, folder(), Use::Marks).is_err());
    assert!(
        entry
            .start(&index, sessions, folder(), Use::Compare)
            .unwrap()
            .active()
    );
}

#[test]
fn equal_regrant_cancels_pending_writes_and_never_upgrades_old_controls() {
    let mut index = ManifestIndex::default();
    let owner = index.register(PACKAGE).unwrap();
    let mut session = Session::enabled(owner.clone(), SCOPE);
    grant(&index, &mut session, Use::Compare);
    grant(&index, &mut session, Use::Marks);
    let entry = Contribution::bind(&index, &session, HOST, &owner, "compare", folder()).unwrap();
    let mut sessions = [session];
    let view = entry
        .start(&index, &mut sessions, folder(), Use::Compare)
        .unwrap();
    let write = entry
        .start(&index, &mut sessions, folder(), Use::Marks)
        .unwrap();
    grant(&index, &mut sessions[0], Use::Marks);
    assert!(!write.active());
    assert!(view.active());
    assert!(
        entry
            .start(&index, &mut sessions, folder(), Use::Marks)
            .is_err()
    );
    sessions[0].disable();
    assert!(!view.active());
    assert!(!entry.available(&index, &sessions, folder(), Use::Compare));
    assert!(
        entry
            .start(&index, &mut sessions, folder(), Use::Compare)
            .is_err()
    );
}

#[test]
fn losing_the_view_also_stops_a_pending_annotation() {
    let mut index = ManifestIndex::default();
    let owner = index.register(PACKAGE).unwrap();
    let mut session = Session::enabled(owner.clone(), SCOPE);
    grant(&index, &mut session, Use::Compare);
    grant(&index, &mut session, Use::Marks);
    let entry = Contribution::bind(&index, &session, HOST, &owner, "compare", folder()).unwrap();
    let mut sessions = [session];
    let writing = entry
        .start(&index, &mut sessions, folder(), Use::Marks)
        .unwrap();
    let child = writing.token().child().unwrap();
    sessions[0].revoke(Capability::UiModal);
    assert!(!writing.active());
    assert!(child.is_cancelled());
    assert!(
        entry
            .start(&index, &mut sessions, folder(), Use::Marks)
            .is_err()
    );
}
