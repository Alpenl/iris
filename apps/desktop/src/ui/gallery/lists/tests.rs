use super::*;
use iris_app::{
    LocalInput,
    resume::{ContentId, ContentRevision, ProfileId},
};
use iris_data::{Profile, ProfileMode, db::Database, playlist::PlaylistStore};

fn key(profile: ProfileId, content: u64) -> MediaKey {
    MediaKey {
        profile,
        content: ContentId(content),
        revision: ContentRevision(1),
    }
}

#[test]
fn a_reopened_list_requires_explicit_grants_in_the_same_window_and_session() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let scope = Scope {
        profile: db.profile_id(),
        session: db.session_id(),
    };
    let first = key(ProfileId(scope.profile), 1);
    let other = key(first.profile, 2);
    let list = PlaylistStore::create(
        &mut db,
        "Test".into(),
        vec![Track::from(first), Track::from(first)],
    )
    .unwrap();
    let page = Page::List(list);
    let dir = root.join("album");
    let path = dir.join("one.mp4");
    let batch = LocalBatch::route([
        LocalInput::Directory {
            path: dir.clone(),
            truncated: false,
        },
        LocalInput::Listed(path.clone()),
        LocalInput::Listed(dir.join("two.mp4")),
    ]);
    let browser = SourceBrowser::new(first.profile, [first, other]).unwrap();
    let mut grants = Grants::default();
    assert!(grants.path(scope.session, first).is_none());
    grants.admit_list(scope, &batch, &browser, &page);
    assert_eq!(grants.path(scope.session, first), Some(&path));
    assert!(grants.path(scope.session, other).is_none());
    assert!(grants.path(scope.session + 1, first).is_none());
    assert!(
        grants
            .path(
                scope.session,
                MediaKey {
                    revision: ContentRevision(2),
                    ..first
                }
            )
            .is_none()
    );
    let second_window = Grants::default();
    assert!(second_window.path(scope.session, first).is_none());
    assert!(grants.grant(scope.session + 1, other, dir.join("two.mp4")));
    assert!(grants.path(scope.session, first).is_none());
}

#[test]
fn the_same_slot_after_another_scan_is_not_the_same_offered_track() {
    let media = key(ProfileId(7), 2);
    let first = SourceBrowser::new(media.profile, [media]).unwrap();
    let second = SourceBrowser::new(media.profile, [media]).unwrap();
    let offered = Offered {
        row: first.row(0).unwrap(),
        path: PathBuf::from("private/sub/clip.mp4"),
    };
    assert_ne!(offered.row, second.row(0).unwrap());
    assert_eq!(offered.track().title.as_deref(), Some("clip.mp4"));
    assert_eq!(offered.track().media, media);
}

#[test]
fn disconnect_retires_only_the_grants_for_that_exact_folder() {
    let a = key(ProfileId(7), 1);
    let b = key(ProfileId(7), 2);
    let base = PathBuf::from(if cfg!(windows) { "C:/" } else { "/" });
    let folder = base.join("clips");
    let sibling = base.join("clips-2").join("one.mp4");
    let mut lists = Lists::default();
    assert!(lists.grants.grant(9, a, folder.join("one.mp4")));
    assert!(lists.grants.grant(9, b, sibling.clone()));
    lists.forget_folder(&folder);
    assert!(lists.grants.path(9, a).is_none());
    assert_eq!(lists.grants.path(9, b), Some(&sibling));
}
