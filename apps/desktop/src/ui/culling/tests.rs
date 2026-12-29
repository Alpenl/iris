//! A comparison binding may only use the decisions shown on this page.
//! Exercise host handles directly. No module or desktop executor is started.
use super::{Approval, Contribution, Folder, ManifestIndex, Registration, Scope, Session, Use};
use iris_app::resume::{ContentId, ContentRevision, MediaKey, ProfileId};
use iris_plugin_host::{Capability, HostSupport, grants::Requester};
use std::time::{Duration, Instant};

const MODULE: &[u8] = br#"{
    "id":"test.photos","name":"Photos","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["ui_modal","annotations"],
    "commands":[{"id":"compare","title":"Compare"},{"id":"settings","title":"Settings"}]
}"#;

fn approval() -> Approval {
    Approval {
        folder: Folder {
            scope: Scope::normal(1, 2, 3, 4),
            source: 5,
            revision: 6,
            left: MediaKey {
                profile: ProfileId(1),
                content: ContentId(7),
                revision: ContentRevision(8),
            },
        },
        command: "compare".into(),
        marks: false,
    }
}

fn grant(index: &ManifestIndex, session: &mut Session, folder: Folder, purpose: Use) {
    session
        .grant(
            index,
            Requester::User,
            folder.access(purpose),
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
}

fn bind(
    index: &ManifestIndex,
    owner: &Registration,
    session: &Session,
    review: &Approval,
) -> Contribution {
    let supported = HostSupport {
        wasm: true,
        capabilities: &[Capability::UiModal, Capability::Annotations],
    };
    Contribution::bind(
        index,
        session,
        supported,
        owner,
        &review.command,
        review.folder,
    )
    .unwrap()
}

#[test]
fn approval_rejects_another_command_window_directory_or_selected_photo() {
    let mut index = ManifestIndex::default();
    let owner = index.register(MODULE).unwrap();
    let review = approval();
    let scoped = review.folder;
    let mut session = Session::enabled(owner.clone(), scoped.scope);
    grant(&index, &mut session, scoped, Use::Compare);
    let entry = bind(&index, &owner, &session, &review);
    assert!(review.matches(&entry, &index, &session));

    let other_command = Approval {
        command: "settings".into(),
        ..approval()
    };
    let settings = bind(&index, &owner, &session, &other_command);
    assert!(!review.matches(&settings, &index, &session));
    let mut another = Session::enabled(owner.clone(), Scope::normal(1, 9, 3, 4));
    grant(&index, &mut another, scoped, Use::Compare);
    assert!(!review.matches(&entry, &index, &another));

    for folder in [
        Folder {
            scope: Scope::normal(1, 9, 3, 4),
            ..scoped
        },
        Folder {
            scope: Scope::normal(1, 2, 9, 4),
            ..scoped
        },
        Folder {
            scope: Scope::normal(1, 2, 3, 9),
            ..scoped
        },
        Folder {
            source: 9,
            ..scoped
        },
        Folder {
            revision: 9,
            ..scoped
        },
        Folder {
            left: MediaKey {
                content: ContentId(9),
                ..scoped.left
            },
            ..scoped
        },
        Folder {
            left: MediaKey {
                revision: ContentRevision(9),
                ..scoped.left
            },
            ..scoped
        },
    ] {
        let changed = Approval {
            folder,
            ..approval()
        };
        assert!(!changed.matches(&entry, &index, &session));
    }
}

#[test]
fn a_missing_replaced_or_unreviewed_marks_grant_cannot_mount() {
    let mut index = ManifestIndex::default();
    let owner = index.register(MODULE).unwrap();
    let read = approval();
    let edit = Approval {
        marks: true,
        ..approval()
    };
    let mut session = Session::enabled(owner.clone(), read.folder.scope);
    grant(&index, &mut session, read.folder, Use::Compare);
    let readonly = bind(&index, &owner, &session, &read);
    assert!(!edit.matches(&readonly, &index, &session));
    grant(&index, &mut session, edit.folder, Use::Marks);
    let entry = bind(&index, &owner, &session, &edit);
    assert!(!read.matches(&entry, &index, &session));
    assert!(edit.matches(&entry, &index, &session));
    let job = entry
        .start(
            &index,
            std::slice::from_mut(&mut session),
            edit.folder,
            Use::Marks,
        )
        .unwrap();
    session.revoke(Capability::Annotations);
    assert!(!job.active());
    assert!(!edit.matches(&entry, &index, &session));
    grant(&index, &mut session, edit.folder, Use::Marks);
    assert!(!edit.matches(&entry, &index, &session));
    let fresh = bind(&index, &owner, &session, &edit);
    assert!(edit.matches(&fresh, &index, &session));
    session.disable();
    assert!(!edit.matches(&fresh, &index, &session));
}
