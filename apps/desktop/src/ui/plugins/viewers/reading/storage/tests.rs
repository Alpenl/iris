use super::*;
use crate::{
    profile::{Location, ProfileWorker, SubmitError},
    ui::{
        kit::Appearance,
        plugins::viewers::{
            Action, Origin, Scope,
            reading::{Chapter, Control, Mismatch, Sections, State},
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

fn open(client: &ProfileClient, path: &Path, package: [u8; 32]) -> (Slot, Chapter) {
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
    let slot = Slot::new(profile, local.reading_id(profile.0, &package).unwrap());
    let chapter = Chapter {
        profile,
        revision: local.revision(),
        package,
        locator: "private-page-key".into(),
    };
    (slot, chapter)
}

fn read(client: &ProfileClient, slot: Slot) -> Slot {
    block_on(slot.read(client.clone(), CancelToken::new())).unwrap()
}

fn write(client: &ProfileClient, slot: Slot, mark: Option<Place>) -> Reply {
    block_on(slot.submit(client.clone(), Operation::Replace(mark), CancelToken::new()))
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
    let mut view = State::default();
    let a = Appearance::default();
    view.load(before);
    view.checking(a);
    view.turn(Control::Start);
    view.turn(Control::Next);
    view.turn(Control::Larger);
    let mut pending = vec![];
    view.actions(&mut pending, true);
    assert!(!pending.contains(&Action::Read(Control::Save)));
    assert!(!pending.contains(&Action::Read(Control::Remember)));
    view.opened(Ok(read(&client, first)), &chapter.locator, a);
    assert_eq!(view.sections.selected(before), Some("原段落"));
    assert_eq!(view.size(), Some(18.));
    let mut actions = vec![];
    view.actions(&mut actions, true);
    assert!(actions.contains(&Action::Read(Control::Save)));
    assert!(!actions.contains(&Action::Read(Control::Remember)));
    let mut remote = vec![];
    view.actions(&mut remote, false);
    assert!(!remote.contains(&Action::Read(Control::Save)));
    let mark = Passage::capture(chapter.revision, &view.sections, before).unwrap();
    let saved = write(&client, first, Some(first.place(&chapter.locator, mark))).unwrap();
    let row = block_on(
        client
            .submit(move |db| db.get(Collection::Progress, &saved.key()))
            .unwrap()
            .recv(),
    )
    .unwrap()
    .unwrap()
    .unwrap();
    let encoded = std::str::from_utf8(&row.value).unwrap();
    for private in [
        "private-original",
        "private-page-key",
        "原段落",
        "前言",
        "收尾",
    ] {
        assert!(!encoded.contains(private) && !saved.key().contains(private));
    }
    worker.shutdown().unwrap();
    let worker = writer(&root, Some(client.profile_id()));
    let client = worker.client();
    assert!(matches!(write(&client, saved, None), Err(DbError::Stale)));
    let (other, _) = open(&client, &path, [2; 32]);
    assert!(read(&client, other).mark.is_none());
    let (current, mut chapter) = open(&client, &path, [1; 32]);
    let loaded = read(&client, current);
    let mut view = State::default();
    view.load(before);
    view.opened(Ok(loaded), &chapter.locator, a);
    assert!(view.remembered && view.size().is_none());
    chapter.locator = "a-different-page".into();
    view.complete(a, Control::Locate, Ok(loaded), &chapter, before);
    assert!(view.status.unwrap().contains("其他页"));
    assert_eq!(view.size(), None);
    chapter.locator = "private-page-key".into();
    view.complete(a, Control::Locate, Ok(loaded), &chapter, before);
    assert_eq!(view.sections.selected(before), Some("原段落"));
    assert_eq!(view.size(), Some(18.));

    let revised = format!("修订说明\n{before}");
    fs::write(&path, &revised).unwrap();
    let (current, chapter) = open(&client, &path, [1; 32]);
    let loaded = read(&client, current);
    view.load(&revised);
    view.complete(a, Control::Locate, Ok(loaded), &chapter, &revised);
    assert_eq!(view.sections.index(), Some(2));
    assert!(view.status.unwrap().contains("唯一"));
    let ambiguous = format!("原段落\n{revised}");
    view.load(&ambiguous);
    view.turn(Control::Start);
    view.complete(a, Control::Locate, Ok(loaded), &chapter, &ambiguous);
    assert_eq!(view.sections.index(), Some(0));
    assert!(view.status.unwrap().contains("多处"));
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
    let worker = block_on(ProfileWorker::start(root.clone(), ProfileMode::Normal)).unwrap();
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
    assert!(matches!(
        write(&client, first, Some(mark)),
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        write(&client, slot, Some(mark)),
        Err(DbError::Conflict)
    ));
    assert!(read(&client, slot).mark.is_none());
    let key = slot.key();
    let revision = block_on(
        client
            .submit(move |db| {
                db.commit(
                    db.session_id(),
                    &[Change {
                        collection: Collection::Progress,
                        key: &key,
                        expected: cleared.revision,
                        value: b"{}",
                    }],
                )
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
    let before = "intro\nshared\nend";
    sections.reset(before);
    sections.select(Some(1));
    let mark = Passage::capture(revision, &sections, before).unwrap();
    let after = "prefix\nshared\nintro\nshared\nend";
    sections.reset(after);
    assert_eq!(
        mark.locate(revision, &sections, after),
        Err(Mismatch::Ambiguous)
    );
    // With the same page and same revision, the chosen duplicate is known.
    sections.select(Some(3));
    let repeated = Passage::capture(revision, &sections, after).unwrap();
    assert_eq!(repeated.locate(revision, &sections, after), Ok((3, false)));
    // A file of unchanged length can have a new revision while the viewer
    // renders the same page. A duplicate then requires manual review.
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
