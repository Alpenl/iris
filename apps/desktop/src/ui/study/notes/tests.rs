use super::{CancelToken, DbError, Edit, Key, Reply, Request, destination, source};
use crate::ui::study::NoteTarget;
use iris_data::{Profile, ProfileMode, annotations::Draft, db::Database};
use std::{fs, io::Cursor};

fn call(db: &mut Database<'_>, request: Request) -> Result<Reply, DbError> {
    let owner = (db.profile_id(), db.session_id());
    source::run(db, owner, &CancelToken::new(), request)
}

#[test]
fn offline_restart_can_find_edit_and_export_an_unmatched_original_with_image() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut encoder = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(6, 5)
        .write_to(&mut encoder, image::ImageFormat::Jpeg)
        .unwrap();
    let jpeg = encoder.into_inner();
    let mut image = iris_base::fs_util::new_file::NewFile::selected(&root.join("frame.jpg"))
        .unwrap()
        .stage(jpeg.len() as u64, None)
        .unwrap();
    image.append(&jpeg).unwrap();
    let digest = iris_base::text::hex_encode(&image.publish(|| true).unwrap());
    let stem = "e".repeat(64);
    let tail =
        format!("\r\n[时间](#t=42&media={stem})\r\n> 字幕\r\n> 转写\r\n![帧](attachment:{digest})");
    let initial = format!("最初{tail}");
    let mut imported = Draft::import(&db, &stem, initial.clone(), None).unwrap();
    imported.attach(&db, &digest, &jpeg).unwrap();
    let note = imported.save(&mut db).unwrap();
    assert_eq!(note.target(), NoteTarget::Unmatched(stem));
    let stale = (db.profile_id(), db.session_id());
    drop(db);
    drop(profile);

    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    assert!(matches!(
        source::run(
            &mut db,
            stale,
            &CancelToken::new(),
            Request::List(String::new())
        ),
        Err(DbError::Stale)
    ));
    let Reply::Loaded(history) = call(&mut db, Request::List("字幕".into())).unwrap() else {
        panic!()
    };
    let selected = history.document.unwrap();
    assert_eq!(selected.body(), initial);
    let Reply::Saved(updated) = call(
        &mut db,
        Request::Write(Edit::Line(selected.selection, 0), "修订".into()),
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(updated.body(), format!("修订{tail}"));
    assert_eq!(updated.target, note.target());
    let path = root.join("export.zip");
    let earlier = destination(path.clone()).unwrap();
    let current = destination(path.clone()).unwrap();
    let concurrent = destination(path.clone()).unwrap();
    assert!(matches!(
        call(&mut db, Request::Export(selected.selection, earlier)),
        Err(DbError::Conflict)
    ));
    assert!(!path.exists());
    assert!(matches!(
        call(&mut db, Request::Export(updated.selection, current)),
        Ok(Reply::Exported(0))
    ));
    let bytes = fs::read(&path).unwrap();
    // The existing profile exporter stores these members verbatim.
    for member in [
        "original.md",
        "note.md",
        "note.json",
        &format!("attachments/{digest}.jpg"),
        updated.body(),
    ] {
        assert!(bytes.windows(member.len()).any(|w| w == member.as_bytes()));
    }
    assert!(bytes.windows(jpeg.len()).any(|w| w == jpeg.as_slice()));
    assert!(matches!(
        call(&mut db, Request::Export(updated.selection, concurrent)),
        Err(DbError::Stale)
    ));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(destination(path).is_err());

    // Never replay a stale line number against another editor's text. The
    // explicit copy is based on the old selection, with the same image.
    let edit = Edit::Line(selected.selection, 2);
    assert!(matches!(
        call(&mut db, Request::Write(edit, "> 我的文字".into())),
        Err(DbError::Conflict)
    ));
    assert!(updated.conflict_copy(edit, "越期".into()).is_none());
    assert!(
        selected
            .conflict_copy(Edit::New(None), "改目标".into())
            .is_none()
    );
    let save_copy = || selected.conflict_copy(edit, "> 我的文字".into()).unwrap();
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let owner = (db.profile_id(), db.session_id());
    assert!(matches!(
        source::run(&mut db, owner, &cancelled, save_copy()),
        Err(DbError::Stale)
    ));
    assert_eq!(db.search_notes("").unwrap().matches.len(), 1);
    let Reply::Saved(copy) = call(&mut db, save_copy()).unwrap() else {
        panic!()
    };
    let Key::Saved(copy_id) = copy.selection.key else {
        panic!()
    };
    assert!(copy.copy);
    assert_ne!(copy_id, note.id());
    assert_eq!(db.note(copy_id).unwrap().conflict_of(), Some(note.id()));
    assert_eq!(copy.target, note.target());
    assert_eq!(copy.body(), initial.replace("> 字幕", "> 我的文字"));
    assert_eq!(db.note(note.id()).unwrap().markdown(), updated.body());
    let copy_path = root.join("copy.zip");
    let export = Request::Export(copy.selection, destination(copy_path.clone()).unwrap());
    assert!(matches!(call(&mut db, export), Ok(Reply::Exported(0))));
    let archive = fs::read(copy_path).unwrap();
    for content in [copy.body().as_bytes(), jpeg.as_slice()] {
        assert!(archive.windows(content.len()).any(|bytes| bytes == content));
    }
    assert_eq!(fs::read(root.join("frame.jpg")).unwrap(), jpeg);
}

#[test]
fn cancellation_after_sync_does_not_publish_or_leave_a_staging_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    draft.markdown = "待打包".into();
    let note = draft.save(&mut db).unwrap();
    let folder = root.join("selected");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("note.zip");
    let mut staged = false;
    let result = note.export_checked(&db, &path, || {
        staged |= fs::read_dir(&folder).unwrap().next().is_some();
        !staged
    });
    assert!(staged);
    assert!(matches!(result, Err(DbError::Stale)));
    assert!(!path.exists());
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    assert_eq!(db.note(note.id()).unwrap().markdown(), "待打包");
}

#[test]
fn cancelled_window_and_peer_draft_block_stale_edits_and_drafts_recover_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let Reply::Saved(doc) = call(&mut db, Request::Write(Edit::New(None), "正文".into())).unwrap()
    else {
        panic!()
    };
    let Key::Saved(id) = doc.selection.key else {
        panic!()
    };
    let stopped = CancelToken::new();
    let queued = stopped.clone();
    stopped.cancel();
    let request = || Request::Write(Edit::Append(doc.selection), "越期".into());
    assert!(matches!(
        source::run(&mut db, owner, &queued, request()),
        Err(DbError::Stale)
    ));
    let mut peer = db.note(id).unwrap().edit().unwrap();
    peer.markdown.push_str("\n草稿");
    peer.checkpoint(&mut db).unwrap();
    assert!(matches!(call(&mut db, request()), Err(DbError::Conflict)));
    let Reply::Loaded(history) = call(&mut db, Request::List(String::new())).unwrap() else {
        panic!()
    };
    let Reply::Selected(_, recovered) = call(&mut db, history.adjacent(true).unwrap()).unwrap()
    else {
        panic!()
    };
    assert!(matches!(recovered.selection.key, Key::Draft(_)));
    assert!(
        recovered
            .conflict_copy(Edit::Append(recovered.selection), "不可挪用草稿".into())
            .is_none()
    );
    let copy = doc
        .conflict_copy(Edit::Append(doc.selection), "独立文字".into())
        .unwrap();
    let Reply::Saved(separate) = call(&mut db, copy).unwrap() else {
        panic!()
    };
    assert!(separate.copy);
    assert_eq!(separate.body(), "正文\n\n独立文字");
    assert_eq!(db.note(id).unwrap().markdown(), "正文");
    assert_eq!(db.drafts().unwrap().open.len(), 1);
    let restore = || Request::Write(Edit::Recover(recovered.selection), String::new());
    assert!(matches!(call(&mut db, restore()), Ok(Reply::Saved(_))));
    assert!(matches!(call(&mut db, restore()), Err(DbError::Conflict)));
    assert_eq!(db.note(id).unwrap().markdown(), "正文\n草稿");
}

#[test]
fn invalid_destinations_and_missing_attachments_are_explicit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    // A canonical Windows root is verbatim, so joining ".." can erase the
    // component before validation. Exercise the original path spelling.
    let mut traversal = root.as_os_str().to_owned();
    traversal.push(std::path::MAIN_SEPARATOR_STR);
    traversal.push("..");
    traversal.push(std::path::MAIN_SEPARATOR_STR);
    traversal.push("other.zip");
    let traversal = std::path::PathBuf::from(traversal);
    assert!(
        traversal
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    );
    assert!(destination(traversal).is_err());
    for name in ["unsafe\u{202e}.zip", "media.mkv"] {
        assert!(destination(root.join(name)).is_err());
    }
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    let reference = format!("![missing](attachment:{})", "a".repeat(64));
    draft.markdown = reference.clone();
    draft.save(&mut db).unwrap();
    let Reply::Loaded(history) = call(&mut db, Request::List(String::new())).unwrap() else {
        panic!()
    };
    let selected = history.document.unwrap().selection;
    let output = root.join("missing.zip");
    assert!(matches!(
        call(
            &mut db,
            Request::Export(selected, destination(output.clone()).unwrap())
        ),
        Ok(Reply::Exported(1))
    ));
    let bytes = fs::read(output).unwrap();
    assert!(
        bytes
            .windows(reference.len())
            .any(|w| w == reference.as_bytes())
    );
}

#[test]
fn recreated_directory_cannot_take_over_a_reviewed_destination() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let Reply::Saved(doc) = call(&mut db, Request::Write(Edit::New(None), "原作".into())).unwrap()
    else {
        panic!()
    };
    let folder = root.join("chosen");
    let retired = root.join("retired");
    fs::create_dir(&folder).unwrap();
    let reviewed = destination(folder.join("note.zip")).unwrap();
    #[cfg(windows)]
    {
        // The selected directory is held without FILE_SHARE_DELETE.
        assert!(fs::rename(&folder, &retired).is_err());
        assert!(matches!(
            call(&mut db, Request::Export(doc.selection, reviewed)),
            Ok(Reply::Exported(0))
        ));
        assert!(folder.join("note.zip").exists());
        assert!(!retired.exists());
    }
    #[cfg(unix)]
    {
        fs::rename(&folder, &retired).unwrap();
        fs::create_dir(&folder).unwrap();
        assert!(matches!(
            call(&mut db, Request::Export(doc.selection, reviewed)),
            Err(DbError::Stale)
        ));
        assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
        assert_eq!(fs::read_dir(retired).unwrap().count(), 0);
    }
}
