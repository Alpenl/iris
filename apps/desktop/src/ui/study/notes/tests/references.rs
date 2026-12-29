//! No plugin, seek or permission fixture. Exercise the same profile reads,
//! editorial changes and navigation decisions as the ordinary notes dialog.
use super::super::{Citation, Edit, Key, Reply, Request, source};
use super::call;
use crate::ui::study::{Addition, NoteTarget, work};
use iris_app::{
    Player,
    resume::{Target, TimeLink},
};
use iris_data::{
    Profile, ProfileMode,
    annotations::Draft,
    db::{Database, DbError},
    library::{AuthorizedFile, LibraryIndex},
};
use std::{fs, time::Duration};

fn with_media(test: impl FnOnce(&mut Database<'_>, Target, Target)) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("media");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("source.mkv");
    fs::write(&path, b"local video").unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let file = AuthorizedFile {
        path: path.clone(),
        captured: None,
    };
    let scan = index.revision().scan(&dir, [Ok(file)]).unwrap();
    index.publish(&mut db, scan).unwrap();
    let mut player = Player::default();
    let target = Target {
        session: db.session_id(),
        mode: ProfileMode::Normal,
        media: index.view().entries().next().unwrap().key,
        load: player.open(path.clone()).unwrap().id(),
    };
    let later = Target {
        load: player.open(path).unwrap().id(),
        ..target
    };
    test(&mut db, target, later);
}

fn history(db: &mut Database<'_>) -> source::History {
    let Reply::Loaded(list) = call(db, Request::List(String::new())).unwrap() else {
        panic!()
    };
    list
}

#[test]
fn saved_highlight_round_trips_in_milliseconds_without_the_sender_or_a_second_append() {
    with_media(|db, target, reopened| {
        let digest = work::digest(db, target).unwrap();
        let mut draft = Draft::new(db, NoteTarget::Media(target.media)).unwrap();
        draft.markdown = "旧文\r\n    [纯文本](#t=9)\r\n[旧时间](#t=42)".into();
        let note = draft.save(db).unwrap();
        let point = TimeLink {
            position_ms: 1257,
            media: Some(digest),
        };
        db.append_note(
            note.append_target().unwrap(),
            Addition::Highlight(point.clone()),
        )
        .unwrap();
        let initial = db.note(note.id()).unwrap().markdown().to_owned();
        let mut list = history(db);
        let doc = list.document.as_ref().unwrap();
        assert_eq!(doc.links.len(), 2);
        assert_eq!(doc.links[1].1, point);
        assert_eq!(doc.links[0].0, 2);
        let cut = (target, Duration::from_secs(2));
        let link = Citation {
            selection: doc.selection,
            index: 1,
            cut,
        };
        assert!(link.current(Some(cut), doc.selection, 1));
        assert!(!link.current(Some((reopened, cut.1)), doc.selection, 1));
        assert!(!link.current(Some((target, Duration::from_secs(3))), doc.selection, 1));
        assert!(!link.current(Some(cut), doc.selection, 0));
        assert!(
            matches!(call(db, Request::Seek(link)), Ok(Reply::Seek(_, t)) if t == Duration::from_millis(1257))
        );
        let bare = Citation { index: 0, ..link };
        assert!(
            matches!(call(db, Request::Seek(bare)), Ok(Reply::Seek(_, t)) if t == Duration::from_millis(42))
        );
        let outside = Citation {
            cut: (target, Duration::from_millis(1256)),
            ..link
        };
        for stale in [outside, Citation { index: 2, ..link }] {
            assert!(call(db, Request::Seek(stale)).is_err());
            assert!(call(db, Request::Write(Edit::Quote(stale), "错误片段".into())).is_err());
        }
        let mut other = Draft::new(db, NoteTarget::General).unwrap();
        other.markdown = "另一份".into();
        other.save(db).unwrap();
        let Reply::Returned(found, Some(1)) = call(db, Request::Return(link)).unwrap() else {
            panic!()
        };
        assert_eq!(found.at, 1);
        assert_eq!(found.document.unwrap().body(), initial);
        let write = || Request::Write(Edit::Quote(link), "第二段纪要".into());
        let Reply::Saved(saved) = call(db, write()).unwrap() else {
            panic!()
        };
        assert!(saved.body().starts_with(&initial));
        let (last, appended) = saved.links.last().unwrap();
        assert_eq!(appended, &point);
        assert!(*last > saved.links[1].0);
        assert!(
            saved
                .body()
                .lines()
                .nth(*last)
                .unwrap()
                .contains("第二段纪要")
        );
        assert_eq!(saved.body().matches("第二段纪要").count(), 1);
        assert!(call(db, write()).is_err());
        assert!(call(db, Request::Seek(link)).is_err());
        assert!(matches!(
            call(db, Request::Return(link)),
            Ok(Reply::Returned(_, None))
        ));
        list.remember(saved, Some(Edit::Quote(link)));
        let undo = list.undo.as_ref().unwrap().clone();
        let Reply::Saved(restored) = call(db, Request::Undo(undo.clone())).unwrap() else {
            panic!()
        };
        assert_eq!(restored.body(), initial);
        assert!(call(db, Request::Undo(undo)).is_err());
        assert_eq!(db.note(note.id()).unwrap().markdown(), initial);
    });
}

#[test]
fn only_live_links_from_the_selected_revision_can_seek_or_receive_an_annotation() {
    with_media(|db, target, _| {
        let digest = work::digest(db, target).unwrap();
        let other = "f".repeat(64);
        for (kind, fragment, allowed) in [
            (NoteTarget::General, "#t=12".to_owned(), false),
            (
                NoteTarget::Unmatched(digest.clone()),
                format!("#t=12&media={digest}"),
                false,
            ),
            (
                NoteTarget::Media(target.media),
                format!("#t=12&media={other}"),
                false,
            ),
            (NoteTarget::General, format!("#t=12&media={digest}"), true),
        ] {
            let mut draft = Draft::new(db, kind).unwrap();
            draft.markdown = format!("~~~\n[x](#t=5)\n~~~\n    [x](#t=6)\n[t]({fragment})");
            let saved = draft.save(db).unwrap();
            let doc = history(db).document.unwrap();
            assert_eq!(doc.links.len(), 1);
            let link = Citation {
                selection: doc.selection,
                index: 0,
                cut: (target, Duration::from_secs(1)),
            };
            assert_eq!(call(db, Request::Seek(link)).is_ok(), allowed);
            let queued = super::CancelToken::new();
            queued.cancel();
            let owner = (db.profile_id(), db.session_id());
            let update = || Request::Write(Edit::Quote(link), "批注".into());
            assert!(matches!(
                source::run(db, owner, &queued, update()),
                Err(DbError::Stale)
            ));
            if !allowed {
                assert!(call(db, update()).is_err());
            }
            let mut peer = saved.edit().unwrap();
            peer.markdown.push_str("\n别窗修改");
            peer.checkpoint(db).unwrap();
            assert!(call(db, update()).is_err());
            assert_eq!(db.note(saved.id()).unwrap().markdown(), doc.body());
        }
    });
}

#[test]
fn saving_and_undoing_keep_neighboring_rows_and_never_overwrite_an_intervening_edit() {
    with_media(|db, _, _| {
        for text in ["甲", "乙", "丙"] {
            call(db, Request::Write(Edit::New(None), text.into())).unwrap();
        }
        let mut list = history(db);
        let original = list.rows.clone();
        let Reply::Selected(i, selected) = call(db, list.adjacent(true).unwrap()).unwrap() else {
            panic!()
        };
        list.at = i;
        let append = Edit::Append(selected.selection);
        list.document = Some(selected);
        let Reply::Saved(saved) = call(db, Request::Write(append, "补充".into())).unwrap() else {
            panic!()
        };
        let Key::Saved(id) = saved.selection.key else {
            panic!()
        };
        list.remember(saved, Some(append));
        assert_eq!(list.at, 1);
        assert!(list.rows == original);
        let undo = list.undo.take().unwrap();
        let mut peer = db.note(id).unwrap().edit().unwrap();
        peer.markdown.push_str("\n他人编辑");
        peer.save(db).unwrap();
        assert!(matches!(
            call(db, Request::Undo(undo)),
            Err(DbError::Conflict)
        ));
        assert_eq!(db.note(id).unwrap().markdown(), "乙\n\n补充\n他人编辑");
    });
}
