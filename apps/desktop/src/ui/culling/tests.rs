//! A comparison binding may only use the decisions shown on this page.
//! Exercise host handles directly. No module or desktop executor is started.
use super::{Approval, Contribution, Folder, ManifestIndex, Registration, Scope, Session, Use};
use iris_app::resume::{ContentId, ContentRevision, MediaKey, ProfileId};
use iris_plugin_host::{Capability, HostSupport, grants::Requester};
use std::time::{Duration, Instant};

const MODULE: &[u8] = br#"{
    "id":"test.photos","name":"Photos","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["ui_modal","annotations"],
    "commands":[{"id":"photo_compare","title":"Compare"},{"id":"settings","title":"Settings"}]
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
        command: "photo_compare".into(),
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
    assert!(!other_command.matches(&settings, &index, &session));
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
        assert!(
            !Approval {
                folder,
                ..approval()
            }
            .matches(&entry, &index, &session)
        );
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

#[test]
fn two_photos_stay_pinned_and_follow_only_an_explicit_directory_selection() {
    use super::{directory_album, selected_directory};
    use iris_app::{LocalBatch, LocalInput, playlist::SourceBrowser};
    use std::path::PathBuf;

    let root = PathBuf::from(if cfg!(windows) { "C:/album" } else { "/album" });
    let mut batch = LocalBatch::route([
        LocalInput::Directory {
            path: root.clone(),
            truncated: false,
        },
        LocalInput::Listed(root.join("left.jpg")),
        LocalInput::Listed(root.join("right.jpg")),
    ]);
    let left = approval().folder.left;
    let right = MediaKey {
        content: ContentId(9),
        ..left
    };
    let scope = approval().folder.scope;
    let source = SourceBrowser::new(left.profile, [left, right]).unwrap();
    assert!(selected_directory(&batch, &source, scope, left).is_none());
    batch.select_media(1).unwrap();
    for missing in [
        Scope::Private,
        Scope::Safe,
        Scope::normal(1, 0, 3, 4),
        Scope::normal(1, 2, 0, 4),
        Scope::normal(1, 2, 3, 0),
    ] {
        assert!(selected_directory(&batch, &source, missing, left).is_none());
    }
    let folder = selected_directory(&batch, &source, scope, left).unwrap();
    let mut pair = directory_album(&batch, &source, folder).unwrap();
    let row = pair.right();
    assert_eq!(row.media(), right);
    pair.magnify(true);
    assert!(pair.zoom() > 1.);
    assert!(!pair.step(true));
    assert_eq!(pair.saved(&row, right), Some(false));
    assert_eq!(pair.left().media(), left);
    assert_eq!(pair.right().media(), right);
    batch.select_media(2).unwrap();
    assert!(directory_album(&batch, &source, folder).is_none());
}
