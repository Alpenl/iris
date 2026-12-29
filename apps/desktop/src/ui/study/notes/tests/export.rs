use super::super::frames::{self, Decoded, Location};
use super::{CancelToken, DbError, Reply, Request, call, destination, source};
use crate::ui::study::NoteTarget;
use iris_data::{
    Profile, ProfileMode,
    annotations::{Draft, FrameIssue},
    db::Database,
};
use std::{fs, io::Cursor};

#[test]
fn review_refuses_profile_files_stale_sessions_and_replaced_publication_targets() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let text = "旧作：字幕摘录与时间 [片段](#t=4300)";
    let mut draft = Draft::import(&db, &"e".repeat(64), text.into(), None).unwrap();
    let note = draft.save(&mut db).unwrap();
    let Reply::Loaded(history) = call(&mut db, Request::List("  字幕摘录  ".into())).unwrap()
    else {
        panic!()
    };
    let document = history.document.unwrap();
    let selected = document.selection;
    let review = |candidate, who, token: &CancelToken| {
        source::review(&db, who, token, selected, destination(candidate).unwrap())
    };
    let token = CancelToken::new();
    for path in [
        profile.root().unwrap().join("inside.zip"),
        profile.works_dir().unwrap().join("inside.zip"),
    ] {
        assert!(matches!(
            review(path.clone(), owner, &token),
            Err(DbError::Invalid)
        ));
        assert!(!path.exists());
    }
    let path = root.join("我的笔记.ZIP");
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(matches!(
        review(path.clone(), owner, &cancelled),
        Err(DbError::Stale)
    ));
    assert!(matches!(
        review(path.clone(), (owner.0, owner.1.wrapping_add(1)), &token),
        Err(DbError::Stale)
    ));
    let proposed = review(path.clone(), owner, &token).unwrap();
    assert!(!path.exists());
    fs::write(&path, b"another writer").unwrap();
    assert!(matches!(
        call(&mut db, Request::Export(selected, proposed)),
        Err(DbError::Stale)
    ));
    assert_eq!(fs::read(&path).unwrap(), b"another writer");
    assert_eq!(document.body(), text);
    assert_eq!(db.note(note.id()).unwrap().markdown(), text);
    let path = root.join("changed.zip");
    let changed = destination(path.clone()).unwrap();
    let mut peer = note.edit().unwrap();
    peer.markdown.push_str("\n新版内容");
    let latest = peer.save(&mut db).unwrap();
    assert!(matches!(
        source::review(&db, owner, &token, selected, changed),
        Err(DbError::Conflict)
    ));
    assert!(!path.exists());
    assert_eq!(document.body(), text);
    assert_eq!(db.note(note.id()).unwrap().markdown(), latest.markdown());
}

#[test]
fn a_partial_export_distinguishes_bad_frames_keeps_valid_ones_and_leaves_the_note_searchable() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let frame = |width| {
        let mut image = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(width, 6)
            .write_to(&mut image, image::ImageFormat::Jpeg)
            .unwrap();
        let bytes = image.into_inner();
        let id = iris_base::text::hex_encode(&iris_base::fs_util::new_file::content_sha256(&bytes));
        (bytes, id)
    };
    let (good, included) = frame(7);
    let (bad, damaged) = frame(8);
    let missing = "f".repeat(64);
    let stem = "e".repeat(64);
    let text = format!(
        "旧版 [时间](#t=4300&media={stem})\r\n> 字幕\r\n> 转写\r\n\
         ![可用](attachment:{included})\n![损坏](attachment:{damaged})\n\
         ![缺失](attachment:{missing})\n![重复](attachment:{missing})"
    );
    let mut draft = Draft::import(&db, &stem, text.clone(), None).unwrap();
    draft.attach(&db, &included, &good).unwrap();
    draft.attach(&db, &damaged, &bad).unwrap();
    let note = draft.save(&mut db).unwrap();
    let broken_frame = fs::read_dir(profile.works_dir().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_file() && fs::read(path).unwrap() == bad)
        .unwrap();
    fs::write(&broken_frame, b"damaged fixture").unwrap();
    let owner = (db.profile_id(), db.session_id());
    let output = root.join("reviewed.zip");
    let Reply::Loaded(history) = call(&mut db, Request::List("转写".into())).unwrap() else {
        panic!()
    };
    let original = history.document.unwrap();
    assert_eq!(original.target, NoteTarget::Unmatched(stem.clone()));
    let dest = source::review(
        &db,
        owner,
        &CancelToken::new(),
        original.selection,
        destination(output.clone()).unwrap(),
    )
    .unwrap();
    let Reply::Exported(issues) = call(&mut db, Request::Export(original.selection, dest)).unwrap()
    else {
        panic!()
    };
    assert_eq!(issues.len(), 2);
    assert!(issues.contains(&FrameIssue::Damaged(damaged.clone())));
    assert!(issues.contains(&FrameIssue::Missing(missing.clone())));
    let (first, rows) = frames::omitted(&original, &issues, true).unwrap();
    assert_eq!(first.index, 1);
    assert_eq!(rows, "Frame 2 · Line 5\nFrame 3 · Line 6\nFrame 4 · Line 7");
    assert!(matches!(
        call(&mut db,Request::Frame(first)),
        Ok(Reply::Frame(at, Decoded::Damaged)) if at == first
    ));
    for i in [2, 3] {
        let missing = Location::at(&original, i).unwrap();
        assert!(matches!(
            call(&mut db,Request::Frame(missing)),
            Ok(Reply::Frame(at,Decoded::Missing)) if at == missing
        ));
    }
    let good_frame = Location::at(&original, 0).unwrap();
    assert!(matches!(
        call(&mut db, Request::Frame(good_frame)),
        Ok(Reply::Frame(at,Decoded::Image(pixels))) if at==good_frame && pixels.dimensions()==(7,6)
    ));
    let (summary, list) = super::super::export::report(&issues, false);
    assert!(summary.contains("缺失 1") && summary.contains("损坏 1"));
    assert!(list.contains(&format!("缺失 · attachment:{missing}")));
    assert!(list.contains(&format!("损坏 · attachment:{damaged}")));
    assert!(!list.contains(&included));
    let (_, english) = super::super::export::report(&issues, true);
    assert!(english.contains(&format!("Damaged · attachment:{damaged}")));
    let zip = fs::read(output).unwrap();
    let has = |bytes: &[u8]| zip.windows(bytes.len()).any(|slice| slice == bytes);
    assert!(has(text.as_bytes()));
    assert!(has(&good));
    assert!(!has(b"damaged fixture"));
    for item in [
        format!("![可用](attachments/{included}.jpg)"),
        format!("[时间](#t=4300&media={stem})"),
        format!(r#""Damaged":"{damaged}""#),
        format!(r#""Missing":"{missing}""#),
    ] {
        assert!(has(item.as_bytes()));
    }
    assert_eq!(fs::read(broken_frame).unwrap(), b"damaged fixture");
    assert_eq!(original.body(), text);
    drop(db);
    drop(profile);
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let Reply::Loaded(found) = call(&mut db, Request::List("字幕".into())).unwrap() else {
        panic!()
    };
    let found = found.document.unwrap();
    assert_eq!(found.body(), text);
    assert_eq!(found.selection.revision, note.revision());
    assert_eq!(
        db.note(note.id()).unwrap().frame(&db, &included).unwrap(),
        Some(good)
    );
}

#[cfg(windows)]
#[test]
fn proposed_zip_must_not_be_a_device_or_alternate_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    for leaf in [
        "AUX.zip",
        "con.ZIP",
        "COM¹.zip",
        "LPT9.zip",
        "item:other.zip",
    ] {
        assert!(destination(root.join(leaf)).is_err());
    }
}
