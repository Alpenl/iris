use super::{
    CancelToken, Database, DbError, Draft, Edit, Key, NoteTarget, Profile, ProfileMode, Reply,
    Request, call, fs, source,
};

fn review(db: &mut Database<'_>, at: usize) -> source::Originals {
    let Reply::Originals(view) = call(db, Request::Originals(at)).unwrap() else {
        panic!()
    };
    view
}

#[test]
fn orphan_review_is_read_only_and_confirm_creates_one_detached_draft_across_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let p = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&p).unwrap();
    let works = p.root().unwrap().join("works");
    let existed = works.exists();
    assert_eq!(review(&mut db, 0).count, 0);
    assert_eq!(works.exists(), existed);
    let mut prior = Draft::new(&db, NoteTarget::General).unwrap();
    prior.markdown = "unfinished".into();
    prior.checkpoint(&mut db).unwrap();
    let active = prior.append_target(&db).unwrap();
    let path = p.works_dir().unwrap().join("interrupted.md");
    let text = format!("外部修订\r\n![图](attachment:{})", "e".repeat(64));
    fs::write(&path, &text).unwrap();
    let before = db.revision().unwrap();
    let first = review(&mut db, 0);
    let other = review(&mut db, 0);
    assert_eq!(first.selected.as_ref().unwrap().markdown(), text);
    assert_eq!(db.revision().unwrap(), before);
    assert!(first.adjacent(true).is_none());
    let Reply::Restored(doc) = call(&mut db, first.confirm().unwrap()).unwrap() else {
        panic!()
    };
    assert!(matches!(doc.selection.key, Key::Draft(_)));
    assert_eq!(doc.target, NoteTarget::General);
    assert_eq!(doc.body(), text);
    assert!(doc.frames.is_empty());
    assert!(matches!(
        call(&mut db, other.confirm().unwrap()),
        Err(DbError::Conflict)
    ));
    assert!(prior.append_target(&db).unwrap() == active);
    assert!(db.search_notes("").unwrap().matches.is_empty());
    assert_eq!(db.drafts().unwrap().open.len(), 2);
    drop(db);
    drop(p);
    let p = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&p).unwrap();
    assert!(review(&mut db, 0).confirm().is_none());
    let Reply::Loaded(history) = call(&mut db, Request::List(String::new())).unwrap() else {
        panic!()
    };
    let reopened = history
        .rows
        .iter()
        .enumerate()
        .find_map(|(i, k)| {
            let Reply::Selected(_, doc) = call(&mut db, Request::Select(i, *k)).unwrap() else {
                panic!()
            };
            (doc.body() == text).then_some(doc.selection)
        })
        .unwrap();
    let Reply::Saved(saved) = call(
        &mut db,
        Request::Write(Edit::Recover(reopened), String::new()),
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(saved.body(), text);
    let Key::Saved(id) = saved.selection.key else {
        panic!()
    };
    assert!(db.note(id).unwrap().frame_image(&db, 0).unwrap().is_none());
    assert!(review(&mut db, 0).confirm().is_none());
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    assert_eq!(db.drafts().unwrap().open[0].markdown, "unfinished");
}

#[test]
fn orphan_view_never_transfers_consent_to_a_new_file_owner_or_session() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    assert!(Profile::open(&root, ProfileMode::Private).is_err());
    let p = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&p).unwrap();
    let path = p.works_dir().unwrap().join("one.md");
    fs::write(&path, "original").unwrap();
    let first = review(&mut db, 0);
    let owner = (db.profile_id(), db.session_id());
    let stop = CancelToken::new();
    stop.cancel();
    assert!(matches!(
        source::run(&mut db, owner, &stop, first.confirm().unwrap()),
        Err(DbError::Stale)
    ));
    let before = db.revision().unwrap();
    assert!(matches!(
        first.selected.as_ref().unwrap().restore(&mut db, || false),
        Err(DbError::Stale)
    ));
    assert_eq!(db.revision().unwrap(), before);
    let tmp2 = tempfile::tempdir().unwrap();
    let other = Profile::open(&tmp2.path().canonicalize().unwrap(), ProfileMode::Normal).unwrap();
    let mut db2 = Database::open(&other).unwrap();
    assert!(matches!(
        call(&mut db2, first.confirm().unwrap()),
        Err(DbError::Stale)
    ));
    assert!(db2.drafts().unwrap().open.is_empty());
    drop(db);
    drop(p);
    let p = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&p).unwrap();
    assert!(matches!(
        call(&mut db, first.confirm().unwrap()),
        Err(DbError::Stale)
    ));
    let stale = review(&mut db, 0);
    fs::rename(&path, root.join("retained.md")).unwrap();
    fs::write(&path, "original").unwrap();
    assert!(matches!(
        call(&mut db, stale.confirm().unwrap()),
        Err(DbError::Stale)
    ));
    let current = review(&mut db, 0);
    fs::write(&path, "changed").unwrap();
    assert!(matches!(
        call(&mut db, current.confirm().unwrap()),
        Err(DbError::Stale)
    ));
    assert!(db.drafts().unwrap().open.is_empty());
    assert_eq!(fs::read_to_string(&path).unwrap(), "changed");
}

#[test]
fn broken_original_does_not_hide_the_next_readable_revision_or_merge_matching_text() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Profile::open(&tmp.path().canonicalize().unwrap(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&p).unwrap();
    let dir = p.works_dir().unwrap();
    fs::write(dir.join("a.md"), [0xff]).unwrap();
    fs::write(dir.join("b.md"), "same").unwrap();
    fs::write(dir.join("c.md"), "same").unwrap();
    let broken = review(&mut db, 0);
    assert_eq!(broken.count, 3);
    assert!(broken.confirm().is_none());
    for (next, at) in [(true, 1), (false, 2)] {
        let Reply::Originals(view) = call(&mut db, broken.adjacent(next).unwrap()).unwrap() else {
            panic!()
        };
        assert_eq!(view.at, at);
        assert!(matches!(
            call(&mut db, view.confirm().unwrap()),
            Ok(Reply::Restored(_))
        ));
    }
    assert_eq!(db.drafts().unwrap().open.len(), 2);
}
