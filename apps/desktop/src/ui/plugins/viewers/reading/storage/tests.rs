use super::*;
use crate::{
    profile::{Location, ProfileWorker, SubmitError},
    ui::{
        kit::Appearance,
        plugins::viewers::{
            Action, Origin, Scope,
            reading::{Bookmark, Chapter, Control, Mismatch, Sections, State},
        },
    },
};
use futures::executor::block_on;
use iris_data::ProfileMode;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

fn writer(parent: &Path, previous: Option<u64>) -> ProfileWorker {
    let parent = parent.to_path_buf();
    let location = match previous {
        Some(id) => Location::Reopen {
            parent,
            portable: false,
            expected: Some(id),
            inspect: false,
        },
        None => Location::Create {
            parent,
            portable: false,
        },
    };
    block_on(ProfileWorker::start_with(
        location,
        ProfileMode::Normal,
        |_, _| ((), None),
    ))
    .unwrap()
    .0
}

fn open_slot(
    client: &ProfileClient,
    path: &Path,
    package: [u8; 32],
    locator: &str,
    with_meta: bool,
) -> (Slot, Chapter) {
    let profile = (client.profile_id(), client.session_id());
    let file = Origin::Local(path.into())
        .prepare(profile.0, 1)
        .unwrap()
        .bind(
            Scope::normal(profile.0, 1, 1, 0),
            Instant::now() + Duration::from_secs(30),
            &CancelToken::new(),
        )
        .unwrap();
    let local = file.local().unwrap();
    local.verify().unwrap();
    let mut slot = Slot::new(profile, local.reading_id(profile.0, &package).unwrap());
    if with_meta {
        slot = slot.with_file_meta(
            local.file_id(profile.0).unwrap(),
            package,
            local.revision_digest(),
        );
    }
    (
        slot,
        Chapter {
            profile,
            revision: local.revision(),
            package,
            locator: locator.into(),
        },
    )
}

fn open(client: &ProfileClient, path: &Path, package: [u8; 32]) -> (Slot, Chapter) {
    open_slot(client, path, package, "private-page-key", false)
}

fn read(client: &ProfileClient, slot: Slot) -> Slot {
    block_on(slot.read(client.clone(), CancelToken::new())).unwrap()
}

fn write(client: &ProfileClient, slot: Slot, mark: Option<Place>) -> Reply {
    block_on(slot.submit(client.clone(), Operation::Replace(mark), CancelToken::new()))
}

fn raw_progress_row(client: &ProfileClient, key: String) -> String {
    let row = block_on(
        client
            .submit(move |db| db.get(Collection::Progress, &key))
            .unwrap()
            .recv(),
    )
    .unwrap()
    .unwrap()
    .unwrap();
    String::from_utf8(row.value).unwrap()
}

#[test]
fn reopens_a_real_profile_and_recovers_size_only_after_matching_the_authorized_page() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let path = root.join("private-original");
    let before = "前言\n原段落\n收尾";
    fs::write(&path, before).unwrap();
    let worker = writer(&root, None);
    let client = worker.client();
    let (first, chapter) = open(&client, &path, [1; 32]);
    let (mut view, a) = (State::default(), Appearance::default());
    view.load(before);
    view.checking(a);
    view.turn(Control::Start);
    view.turn(Control::Next);
    view.turn(Control::Larger);
    let mut pending = vec![];
    view.actions(&mut pending, true);
    assert!(
        !pending.contains(&Action::Read(Control::Save))
            && !pending.contains(&Action::Read(Control::Remember))
    );
    view.opened(Ok(read(&client, first)), &chapter.locator, a);
    assert_eq!(
        (view.sections.selected(before), view.size()),
        (Some("原段落"), Some(18.))
    );
    let (mut actions, mut remote) = (vec![], vec![]);
    view.actions(&mut actions, true);
    view.actions(&mut remote, false);
    assert!(
        actions.contains(&Action::Read(Control::Save))
            && !actions.contains(&Action::Read(Control::Remember))
            && !remote.contains(&Action::Read(Control::Save))
    );
    let mark = Passage::capture(chapter.revision, &view.sections, before).unwrap();
    let saved = write(&client, first, Some(first.place(&chapter.locator, mark))).unwrap();
    let encoded = raw_progress_row(&client, saved.key());
    for secret in [
        "private-original",
        "private-page-key",
        "原段落",
        "前言",
        "收尾",
    ] {
        assert!(!encoded.contains(secret) && !saved.key().contains(secret));
    }
    worker.shutdown().unwrap();

    let worker = writer(&root, Some(client.profile_id()));
    let client = worker.client();
    assert!(matches!(write(&client, saved, None), Err(DbError::Stale)));
    assert!(
        read(&client, open(&client, &path, [2; 32]).0)
            .mark
            .is_none()
    );
    let (current, mut chapter) = open(&client, &path, [1; 32]);
    let loaded = read(&client, current);
    let mut view = State::default();
    view.load(before);
    view.opened(Ok(loaded), &chapter.locator, a);
    assert!(view.remembered && view.size().is_none());
    chapter.locator = "a-different-page".into();
    view.complete(a, Control::Locate, Ok(loaded), &chapter, before);
    assert!(view.status.unwrap().contains("其他页") && view.size().is_none());
    chapter.locator = "private-page-key".into();
    view.complete(a, Control::Locate, Ok(loaded), &chapter, before);
    assert_eq!(
        (view.sections.selected(before), view.size()),
        (Some("原段落"), Some(18.))
    );

    let revised = format!("修订说明\n{before}");
    fs::write(&path, &revised).unwrap();
    let (current, chapter) = open(&client, &path, [1; 32]);
    let loaded = read(&client, current);
    view.load(&revised);
    view.complete(a, Control::Locate, Ok(loaded), &chapter, &revised);
    assert!(view.sections.index() == Some(2) && view.status.unwrap().contains("唯一"));
    let ambiguous = format!("原段落\n{revised}");
    view.load(&ambiguous);
    view.turn(Control::Start);
    view.complete(a, Control::Locate, Ok(loaded), &chapter, &ambiguous);
    assert!(view.sections.index() == Some(0) && view.status.unwrap().contains("多处"));
    assert_eq!(read(&client, current).revision, saved.revision);

    fs::rename(&path, root.join("retained")).unwrap();
    fs::write(&path, &revised).unwrap();
    assert!(
        read(&client, open(&client, &path, [1; 32]).0)
            .mark
            .is_none()
    );
    worker.shutdown().unwrap();
}

#[test]
fn stale_window_cancellation_corrupt_rows_and_restricted_profiles_cannot_save() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        assert!(matches!(
            block_on(ProfileWorker::start(root.clone(), mode)),
            Err(SubmitError::Disabled)
        ));
    }
    assert!(root.read_dir().unwrap().next().is_none());
    let worker = block_on(ProfileWorker::start(root, ProfileMode::Normal)).unwrap();
    let client = worker.client();
    let slot = Slot::new((client.profile_id(), client.session_id()), [7; 32]);
    assert!(matches!(write(&client, slot, None), Err(DbError::Stale)));
    worker.shutdown().unwrap();

    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let path = root.join("file");
    fs::write(&path, "one").unwrap();
    let worker = writer(&root, None);
    let client = worker.client();
    let (slot, chapter) = open(&client, &path, [7; 32]);
    let mut sections = Sections::default();
    sections.reset("one");
    sections.select(Some(0));
    let mark = slot.place(
        "page",
        Passage::capture(chapter.revision, &sections, "one").unwrap(),
    );
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        block_on(slot.submit(client.clone(), Operation::Replace(Some(mark)), cancel)),
        Err(DbError::Stale)
    ));
    let first = write(&client, slot, Some(mark)).unwrap();
    assert!(matches!(write(&client, slot, None), Err(DbError::Conflict)));
    let cleared = write(&client, first, None).unwrap();
    for s in [first, slot] {
        assert!(matches!(
            write(&client, s, Some(mark)),
            Err(DbError::Conflict)
        ));
    }
    assert!(read(&client, slot).mark.is_none());
    let key = slot.key();
    let expected = cleared.revision;
    let revision = block_on(
        client
            .submit(move |db| {
                let c = Change {
                    collection: Collection::Progress,
                    key: &key,
                    expected,
                    value: b"{}",
                };
                db.commit(db.session_id(), &[c])
            })
            .unwrap()
            .recv(),
    )
    .unwrap()
    .unwrap();
    let loaded = block_on(slot.read(client.clone(), CancelToken::new()));
    assert!(matches!(loaded, Err(DbError::Corrupt)));
    let mut state = State::default();
    state.load("one");
    state.opened(loaded, "page", Appearance::default());
    state.turn(Control::Start);
    let mut actions = vec![];
    state.actions(&mut actions, true);
    for control in [Control::Save, Control::Remember, Control::Forget] {
        assert!(!actions.contains(&Action::Read(control)));
    }
    assert_eq!(
        block_on(client.submit(|db| db.revision()).unwrap().recv())
            .unwrap()
            .unwrap(),
        revision
    );
    worker.shutdown().unwrap();
}

#[test]
fn same_file_stamp_does_not_authorize_an_old_ordinal_after_the_page_changed() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("selected");
    fs::write(&file, b"one fixed source").unwrap();
    let revision = iris_base::fs_util::FileStamp::read(&file).unwrap().unwrap();
    let mut sections = Sections::default();
    let (before, after) = ("intro\nshared\nend", "prefix\nshared\nintro\nshared\nend");
    sections.reset(before);
    sections.select(Some(1));
    let mark = Passage::capture(revision, &sections, before).unwrap();
    sections.reset(after);
    assert_eq!(
        mark.locate(revision, &sections, after),
        Err(Mismatch::Ambiguous)
    );
    sections.select(Some(3));
    let repeated = Passage::capture(revision, &sections, after).unwrap();
    assert_eq!(repeated.locate(revision, &sections, after), Ok((3, false)));
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    let changed = iris_base::fs_util::FileStamp::read(&file).unwrap().unwrap();
    assert_ne!(revision, changed);
    assert_eq!(
        repeated.locate(changed, &sections, after),
        Err(Mismatch::Ambiguous)
    );
}

#[test]
fn viewer_swap_and_source_revision_surface_bilingual_mismatch_without_losing_bookmarks() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let path = root.join("private-book.txt");
    let before = "第一章\n关键段落\n结尾";
    fs::write(&path, before).unwrap();
    let worker = writer(&root, None);
    let client = worker.client();
    let profile = (client.profile_id(), client.session_id());

    let slot_at = |pkg: u8, loc: &str| open_slot(&client, &path, [pkg; 32], loc, true);
    let (slot_v1, chapter_p2) = slot_at(1, "page-2");
    let mut sections = Sections::default();
    sections.reset(before);
    sections.select(Some(1));
    let mark = Passage::capture(chapter_p2.revision, &sections, before).unwrap();
    let win_bookmark = Bookmark::new(slot_at(1, "page-2").1, &sections, before).unwrap();
    assert_eq!(
        win_bookmark.auto_locate_page(&slot_at(1, "page-1").1),
        Some("page-2")
    );
    assert_eq!(win_bookmark.auto_locate_page(&chapter_p2), None);
    assert_eq!(win_bookmark.auto_locate_page(&slot_at(2, "page-1").1), None);

    let saved = write(&client, slot_v1, Some(slot_v1.place("page-2", mark))).unwrap();
    let fencoded = raw_progress_row(&client, Slot::file_key(&slot_v1.file_meta.unwrap().0));
    for secret in ["private-book.txt", "page-2", "关键段落"] {
        assert!(!fencoded.contains(secret));
    }

    let loaded_v2 = read(&client, slot_at(2, "page-1").0);
    assert!(loaded_v2.mark.is_none() && loaded_v2.mismatch == Some(StorageMismatch::ViewerChanged));
    let (mut state, a) = (State::default(), Appearance::default());
    state.load(before);
    state.opened(Ok(loaded_v2), "page-1", a);
    assert!(state.status.unwrap().contains("查看器已更换") && read(&client, saved).mark.is_some());

    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    let (_, new_stamp) = slot_at(1, "page-1");
    assert_eq!(
        new_stamp.revision.object_id(),
        chapter_p2.revision.object_id()
    );
    assert!(
        new_stamp.revision != chapter_p2.revision
            && win_bookmark.auto_locate_page(&new_stamp).is_none()
            && !win_bookmark.matches_file_and_viewer(profile, new_stamp.revision, [1; 32])
    );

    fs::write(&path, format!("修订头\n{before}")).unwrap();
    let loaded_revised = read(&client, slot_at(1, "page-2").0);
    assert!(
        loaded_revised.mark.is_some()
            && loaded_revised.mismatch == Some(StorageMismatch::SourceRevised)
    );
    state.opened(Ok(loaded_revised), "page-2", a);
    assert!(state.status.unwrap().contains("原文件已修订"));

    let _ = write(&client, slot_at(2, "page-1").0, None).unwrap();
    assert_eq!(
        read(&client, slot_at(2, "page-1").0).mismatch,
        Some(StorageMismatch::ViewerChanged)
    );

    assert!(write(&client, loaded_revised, None).unwrap().mark.is_none());
    let clean = read(&client, slot_at(2, "page-1").0);
    assert!(clean.mark.is_none() && clean.mismatch.is_none());
    worker.shutdown().unwrap();
}
