//! Consumer tests use the actual profile, SQLite coordinator and exported ZIP.
use iris_core::{
    annotations::{ColorLabel, Mark, NoteTarget, PhotoColorFilter, PhotoFilter, References},
    library::{ContentId, ContentRevision, MediaKey, ProfileId},
};
use iris_data::{
    Profile, ProfileMode,
    annotations::{Draft, FrameIssue, MarkHistory},
    db::{Change, Collection, Database, DbError},
};
use std::{
    fs,
    io::{Cursor, Read},
};

fn media(db: &Database<'_>) -> MediaKey {
    MediaKey {
        profile: ProfileId(db.profile_id()),
        content: ContentId(1),
        revision: ContentRevision(9),
    }
}

fn sha(bytes: &[u8]) -> String {
    iris_base::text::hex_encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

#[test]
fn undo_redo_and_filter_use_the_current_cut_and_never_rewrite_media() {
    let tmp = tempfile::tempdir().unwrap();
    let original = tmp.path().join("example.jpg");
    fs::write(&original, b"original").unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let key = media(&db);
    let mut left = MarkHistory::default();
    let mut right = MarkHistory::default();
    let empty = db.photo_marks(key).unwrap();
    let mut marks = left.set(&mut db, empty, Mark::Rating(5)).unwrap();
    assert!(matches!(
        right.set(&mut db, empty, Mark::Rating(2)),
        Err(DbError::Conflict)
    ));
    marks = left
        .set(&mut db, marks, Mark::Color(Some(ColorLabel::Orange)))
        .unwrap();
    marks = left.set(&mut db, marks, Mark::Rating(0)).unwrap();
    assert_eq!(marks.value().color(), Some(ColorLabel::Orange));
    marks = left.set(&mut db, marks, Mark::Rejected(true)).unwrap();
    right
        .set(&mut db, marks, Mark::Color(Some(ColorLabel::Blue)))
        .unwrap();
    let restored = left.undo(&mut db).unwrap();
    assert!(!restored.value().rejected());
    assert_eq!(restored.value().color(), Some(ColorLabel::Blue));
    left.redo(&mut db).unwrap();
    let replaced = MediaKey {
        revision: ContentRevision(10),
        ..key
    };
    let mut filter = PhotoFilter {
        color: PhotoColorFilter::Label(ColorLabel::Blue),
        ..PhotoFilter::default()
    };
    assert_eq!(db.filter_marks(&[key, replaced], filter).unwrap(), [key]);
    filter.hide_rejected = true;
    assert!(
        db.filter_marks(&[key, replaced], filter)
            .unwrap()
            .is_empty()
    );
    assert_eq!(fs::read(original).unwrap(), b"original");
}

#[test]
fn peer_rating_round_trip_blocks_only_stale_edits_and_preserves_the_fresh_redo() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let key = media(&db);
    let mut left = MarkHistory::default();
    let mut right = MarkHistory::default();
    let initial = db.photo_marks(key).unwrap();
    let first = left.set(&mut db, initial, Mark::Rating(3)).unwrap();
    let peer = right.set(&mut db, first, Mark::Rating(2)).unwrap();
    let back = right.set(&mut db, peer, Mark::Rating(3)).unwrap();
    assert!(matches!(
        left.set(&mut db, first, Mark::Rating(5)),
        Err(DbError::Conflict)
    ));
    let next = left.set(&mut db, back, Mark::Rating(4)).unwrap();
    left.set(&mut db, next, Mark::Rating(5)).unwrap();
    assert_eq!(left.undo(&mut db).unwrap().value().rating(), 4);
    assert_eq!(left.undo(&mut db).unwrap().value().rating(), 3);
    assert!(matches!(left.undo(&mut db), Err(DbError::Conflict)));
    assert_eq!(db.photo_marks(key).unwrap().value().rating(), 3);
    assert_eq!(left.redo(&mut db).unwrap().value().rating(), 4);
    assert_eq!(left.redo(&mut db).unwrap().value().rating(), 5);
}

#[test]
fn simultaneous_editors_keep_a_conflict_copy_and_recover_a_draft_on_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    draft.markdown = "初稿".to_owned();
    let note = draft.save(&mut db).unwrap();
    let mut a = note.edit().unwrap();
    let mut b = note.edit().unwrap();
    a.markdown = "窗口一".to_owned();
    b.markdown = "窗口二".to_owned();
    let saved = a.save(&mut db).unwrap();
    let earlier = tmp.path().join("outdated.zip");
    assert!(matches!(note.export(&db, &earlier), Err(DbError::Conflict)));
    assert!(!earlier.exists());
    let other = b.save(&mut db).unwrap();
    assert_eq!(other.conflict_of(), Some(saved.id()));
    assert_ne!(other.id(), saved.id());
    b.markdown.push_str("\r\n未保存文本");
    b.checkpoint(&mut db).unwrap();
    drop(db);
    drop(profile);
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    assert!(matches!(b.save(&mut db), Err(DbError::Stale)));
    assert_eq!(db.search_notes("窗口").unwrap().matches.len(), 2);
    assert_eq!(db.note(saved.id()).unwrap().markdown(), "窗口一");
    assert_eq!(db.note(other.id()).unwrap().markdown(), "窗口二");
    let mut recovery = db.drafts().unwrap().open.pop().unwrap();
    assert_eq!(recovery.markdown, "窗口二\r\n未保存文本");
    let mut duplicate = db.drafts().unwrap().open.pop().unwrap();
    recovery.markdown.push('甲');
    recovery.checkpoint(&mut db).unwrap();
    duplicate.markdown.push('乙');
    duplicate.checkpoint(&mut db).unwrap();
    let recovered = db.drafts().unwrap().open;
    assert!(recovered.iter().any(|d| d.markdown.ends_with('甲')));
    assert!(recovered.iter().any(|d| d.markdown.ends_with('乙')));
}

#[test]
fn portable_note_keeps_original_bytes_quoted_text_links_and_verified_jpeg() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut image = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(8, 4)
        .write_to(&mut image, image::ImageFormat::Jpeg)
        .unwrap();
    let bytes = image.into_inner();
    let digest = sha(&bytes);
    let uri = "file:///fixture/A.mkv";
    let key = sha(uri.as_bytes());
    let body = format!(
        "# 标题\r\n[时间](#t=1234&media={key})\r\n> 字幕\r\n> 转写\r\n![帧](attachment:{digest})\r\n"
    );
    let mut draft = Draft::import(&db, &key, body.clone(), Some((media(&db), uri))).unwrap();
    assert!(matches!(
        draft.attach(&db, &digest, b"other"),
        Err(DbError::Corrupt)
    ));
    draft.attach(&db, &digest, &bytes).unwrap();
    let note = draft.save(&mut db).unwrap();
    assert_eq!(note.target(), NoteTarget::Media(media(&db)));
    assert_eq!(note.frame(&db, &digest).unwrap().as_ref(), Some(&bytes));
    assert_eq!(note.frame(&db, "../other.jpg"), Err(DbError::Invalid));
    let output = tmp.path().join("selected.zip");
    assert!(note.export(&db, &output).unwrap().is_empty());
    let archive = fs::read(&output).unwrap();
    assert!(matches!(note.export(&db, &output), Err(DbError::Conflict)));
    assert_eq!(fs::read(&output).unwrap(), archive);
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).unwrap();
    let mut member = |name: &str| {
        let mut data = Vec::new();
        zip.by_name(name).unwrap().read_to_end(&mut data).unwrap();
        data
    };
    assert_eq!(member("original.md"), body.as_bytes());
    assert_eq!(
        member("note.md"),
        References::read(&body).portable().as_bytes()
    );
    assert_eq!(member(&format!("attachments/{digest}.jpg")), bytes);
    let mut unmatched = Draft::import(
        &db,
        &key,
        body.clone(),
        Some((media(&db), "file:///fixture/B.mkv")),
    )
    .unwrap();
    let unmatched = unmatched.save(&mut db).unwrap();
    assert_eq!(unmatched.target(), NoteTarget::Unmatched(key));
    let missing = tmp.path().join("missing.zip");
    assert_eq!(
        unmatched.export(&db, &missing).unwrap(),
        [FrameIssue::Missing(digest.clone())]
    );
    assert_eq!(unmatched.markdown(), body);
    let attachment = fs::read_dir(profile.works_dir().unwrap())
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|e| e == "jpg"))
        .unwrap()
        .path();
    fs::write(&attachment, b"corrupted").unwrap();
    assert_eq!(note.frame(&db, &digest), Err(DbError::Corrupt));
    let damaged = tmp.path().join("damaged.zip");
    assert_eq!(
        note.export(&db, &damaged).unwrap(),
        [FrameIssue::Damaged(digest.clone())]
    );
    let mut zip = zip::ZipArchive::new(fs::File::open(damaged).unwrap()).unwrap();
    let mut report = String::new();
    zip.by_name("note.json")
        .unwrap()
        .read_to_string(&mut report)
        .unwrap();
    assert!(report.contains(&digest) && report.contains("Damaged"));
    assert!(!report.contains(uri));
    assert!(zip.by_name(&format!("attachments/{digest}.jpg")).is_err());
    assert!(matches!(
        draft.attach(&db, &digest, &bytes),
        Err(DbError::Corrupt)
    ));
    assert_eq!(fs::read(&attachment).unwrap(), b"corrupted");
}

#[test]
fn external_edits_stop_publication_and_leave_both_texts_recoverable() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&p).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    draft.markdown = "original".into();
    let note = draft.save(&mut db).unwrap();
    let original = fs::read_dir(p.works_dir().unwrap())
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|e| e == "md"))
        .unwrap()
        .path();
    fs::write(&original, "external").unwrap();
    draft.markdown = "unsaved".into();
    assert!(matches!(draft.save(&mut db), Err(DbError::Corrupt)));
    assert!(matches!(
        note.export(&db, &tmp.path().join("stale.zip")),
        Err(DbError::Corrupt)
    ));
    assert_eq!(fs::read_to_string(&original).unwrap(), "external");
    assert_eq!(db.drafts().unwrap().open[0].markdown, "unsaved");
    assert!(db.recoverable_originals().unwrap().contains(&original));
    let mut detached = db.recover_original(&original).unwrap();
    assert_eq!(detached.markdown, "external");
    let recovered = detached.save(&mut db).unwrap();
    let copy = draft.save_as_copy(&mut db).unwrap();
    assert_eq!(copy.conflict_of(), Some(note.id()));
    assert_eq!(copy.markdown(), "unsaved");
    let search = db.search_notes("EXTERNAL").unwrap();
    assert_eq!(search.unavailable, [note.id()]);
    assert_eq!(search.matches, [recovered.id()]);
    assert_eq!(fs::read_to_string(&original).unwrap(), "external");
}

#[test]
fn unknown_fields_and_stale_checkpoints_are_never_silently_overwritten() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let key = media(&db);
    let mut editor = MarkHistory::default();
    let initial = db.photo_marks(key).unwrap();
    editor.set(&mut db, initial, Mark::Rating(2)).unwrap();
    let (mark_id, mark) = db.list(Collection::PhotoMarks, "").unwrap().pop().unwrap();
    let unknown = br#"{"rating":2,"color":null,"rejected":false,"versions":[1,0,0],"future":1}"#;
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    draft.markdown = "draft".into();
    draft.checkpoint(&mut db).unwrap();
    let (checkpoint_id, checkpoint) = db.list(Collection::NoteDrafts, "").unwrap().pop().unwrap();
    db.commit(
        db.session_id(),
        &[
            Change {
                collection: Collection::PhotoMarks,
                key: &mark_id,
                expected: Some(mark.revision),
                value: unknown,
            },
            Change {
                collection: Collection::NoteDrafts,
                key: &checkpoint_id,
                expected: Some(checkpoint.revision),
                value: br#"{"Future":0}"#,
            },
        ],
    )
    .unwrap();
    assert!(matches!(editor.undo(&mut db), Err(DbError::Corrupt)));
    assert_eq!(
        db.get(Collection::PhotoMarks, &mark_id)
            .unwrap()
            .unwrap()
            .value,
        unknown
    );
    draft.markdown.push_str(" recovered");
    draft.checkpoint(&mut db).unwrap();
    let recovery = db.drafts().unwrap();
    assert_eq!(recovery.damaged_rows, 1);
    assert_eq!(recovery.open.len(), 1);
    assert_eq!(recovery.open[0].markdown, "draft recovered");
    assert_eq!(
        db.get(Collection::NoteDrafts, &checkpoint_id)
            .unwrap()
            .unwrap()
            .value,
        br#"{"Future":0}"#
    );
}

#[test]
fn document_limits_and_profile_boundaries_preserve_the_last_recoverable_text() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    draft.markdown = "📝".repeat(iris_core::annotations::NOTE_BYTES / 4);
    draft.checkpoint(&mut db).unwrap();
    draft.markdown.push('a');
    assert!(matches!(draft.save(&mut db), Err(DbError::Limit)));
    assert_eq!(
        db.drafts().unwrap().open[0].markdown.len(),
        iris_core::annotations::NOTE_BYTES
    );
    let foreign = MediaKey {
        profile: ProfileId(db.profile_id() + 1),
        ..media(&db)
    };
    assert!(matches!(db.photo_marks(foreign), Err(DbError::Stale)));
    assert!(matches!(
        Draft::new(&db, NoteTarget::Media(foreign)),
        Err(DbError::Stale)
    ));
    draft.markdown.truncate(4);
    let note = draft.save(&mut db).unwrap();
    let output = profile.root().unwrap().join("library-backup.zip");
    assert_eq!(note.export(&db, &output), Err(DbError::Invalid));
    assert!(!output.exists());
    let unrelated = tmp.path().join("unrelated.md");
    fs::write(&unrelated, "untouched").unwrap();
    assert!(matches!(
        db.recover_original(&unrelated),
        Err(DbError::Invalid)
    ));
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_redirect_works_or_an_explicit_export() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    draft.markdown = "protected".into();
    let note = draft.save(&mut db).unwrap();
    let target = tmp.path().join("elsewhere");
    let link = tmp.path().join("selected.zip");
    symlink(&target, &link).unwrap();
    assert_eq!(note.export(&db, &link), Err(DbError::Conflict));
    assert!(!target.exists());
    let works = profile.works_dir().unwrap();
    let saved = profile.root().unwrap().join("previous");
    fs::rename(&works, &saved).unwrap();
    symlink(&saved, &works).unwrap();
    draft.markdown = "still in draft".into();
    assert!(draft.save(&mut db).is_err());
    assert_eq!(db.drafts().unwrap().open[0].markdown, "still in draft");
    assert_eq!(fs::read_dir(saved).unwrap().count(), 1);
}

#[test]
fn frame_insertion_survives_a_profile_restart_and_exports_without_a_guest() {
    use iris_core::{annotations::Addition, history::TimeLink};
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::Media(media(&db))).unwrap();
    draft.markdown = "原文".into();
    draft.checkpoint(&mut db).unwrap();
    let offset = draft.markdown.len();
    let target = draft.insertion_target(&db, offset).unwrap();
    let frame = |jpeg| Addition::Frame {
        at: TimeLink {
            position_ms: 325,
            media: Some("a".repeat(64)),
        },
        jpeg,
    };
    assert_eq!(
        draft.insert(&mut db, target, offset, frame(vec![1, 2, 3])),
        Err(DbError::Corrupt)
    );
    assert_eq!(draft.markdown, "原文");
    let mut image = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(8, 4)
        .write_to(&mut image, image::ImageFormat::Jpeg)
        .unwrap();
    let bytes = image.into_inner();
    let digest = sha(&bytes);
    draft
        .insert(&mut db, target, offset, frame(bytes.clone()))
        .unwrap();
    let id = draft.save(&mut db).unwrap().id();
    drop(db);
    drop(profile);
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let db = Database::open(&profile).unwrap();
    let note = db.note(id).unwrap();
    assert_eq!(note.markdown(), draft.markdown);
    assert_eq!(note.frame(&db, &digest).unwrap().unwrap(), bytes);
    let output = tmp.path().join("frame-export.zip");
    assert!(note.export(&db, &output).unwrap().is_empty());
    let mut zip = zip::ZipArchive::new(Cursor::new(fs::read(output).unwrap())).unwrap();
    let mut recovered = Vec::new();
    zip.by_name(&format!("attachments/{digest}.jpg"))
        .unwrap()
        .read_to_end(&mut recovered)
        .unwrap();
    assert_eq!(recovered, bytes);
}

#[test]
fn deliveries_only_commit_the_exact_chosen_revision_and_never_expose_markdown() {
    use iris_core::annotations::Addition;
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    draft.markdown = "已有记录".into();
    let selected = draft.save(&mut db).unwrap();
    let other = Draft::new(&db, NoteTarget::General)
        .unwrap()
        .save(&mut db)
        .unwrap();
    let target = selected.append_target().unwrap();
    let minutes = || Addition::Minutes("[do not seek](#t=9)\n第二行".into());
    let revision = db.append_note(target, minutes()).unwrap();
    assert_eq!(db.append_note(target, minutes()), Err(DbError::Conflict));
    assert_eq!(db.note(other.id()).unwrap().markdown(), "");
    let updated = db.note(selected.id()).unwrap();
    assert_eq!(revision, updated.revision());
    assert_eq!(
        updated.markdown(),
        "已有记录\n\n    [do not seek](#t=9)\n    第二行\n"
    );
    assert!(References::read(updated.markdown()).times.is_empty());
    let mut editing = updated.edit().unwrap();
    editing.markdown.push_str("editor stays open");
    editing.checkpoint(&mut db).unwrap();
    assert_eq!(
        db.append_note(updated.append_target().unwrap(), minutes()),
        Err(DbError::Conflict)
    );
    assert_eq!(
        db.note(selected.id()).unwrap().markdown(),
        updated.markdown()
    );
    assert_eq!(db.drafts().unwrap().open[0].markdown, editing.markdown);
}

#[test]
fn media_additions_checkpoint_only_the_selected_draft_and_reject_late_replies() {
    use iris_core::{annotations::Addition, history::TimeLink};
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let key = media(&db);
    let mut draft = Draft::new(&db, NoteTarget::Media(key)).unwrap();
    draft.markdown = "manual".into();
    let saved = draft.save(&mut db).unwrap();
    let mut a = saved.edit().unwrap();
    let mut b = saved.edit().unwrap();
    a.markdown.push_str(" A");
    b.markdown.push_str(" B");
    a.checkpoint(&mut db).unwrap();
    b.checkpoint(&mut db).unwrap();
    let target = a.append_target(&db).unwrap();
    let at = TimeLink {
        position_ms: 9,
        media: Some("a".repeat(64)),
    };
    let item = || Addition::Excerpt {
        at: at.clone(),
        text: "[*] ![bad](file:///x)".into(),
    };
    db.append_note(target, item()).unwrap();
    assert_eq!(db.append_note(target, item()), Err(DbError::Conflict));
    assert!(a.append_target(&db).is_err());
    assert_eq!(db.note(saved.id()).unwrap().markdown(), "manual");
    let open = db.drafts().unwrap().open;
    assert!(open.iter().any(|d| d.markdown == b.markdown));
    assert!(open.iter().any(|d| d.markdown.starts_with("manual A\n\n")
        && References::read(&d.markdown).times.as_slice() == std::slice::from_ref(&at)));
    let stale = b.append_target(&db).unwrap();
    draft.markdown = "newer".into();
    draft.save(&mut db).unwrap();
    assert_eq!(db.append_note(stale, item()), Err(DbError::Conflict));
    assert_eq!(db.note(saved.id()).unwrap().markdown(), "newer");
}

#[test]
fn active_editor_rejects_a_moved_caret_and_keeps_both_sides_of_a_utf8_insert() {
    use iris_core::{annotations::Addition, history::TimeLink};
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = Draft::new(&db, NoteTarget::Media(media(&db))).unwrap();
    draft.markdown = "前后".into();
    draft.checkpoint(&mut db).unwrap();
    let target = draft.insertion_target(&db, 3).unwrap();
    assert!(draft.insertion_target(&db, 1).is_err());
    let item = || {
        Addition::Highlight(TimeLink {
            position_ms: 325,
            media: Some("b".repeat(64)),
        })
    };
    assert_eq!(
        draft.insert(&mut db, target, 0, item()),
        Err(DbError::Conflict)
    );
    draft.markdown.push('外');
    assert_eq!(
        draft.insert(&mut db, target, 3, item()),
        Err(DbError::Conflict)
    );
    draft.markdown.pop();
    let revision = draft.insert(&mut db, target, 3, item()).unwrap();
    assert_eq!(draft.append_target(&db).unwrap().revision, revision);
    assert!(draft.markdown.starts_with("前\n\n[00:00](#t=325&"));
    assert!(draft.markdown.ends_with("★\n\n后"));
    assert_eq!(
        draft.insert(&mut db, target, 3, item()),
        Err(DbError::Conflict)
    );
    assert_eq!(db.drafts().unwrap().open[0].markdown, draft.markdown);
    let note = draft.save(&mut db).unwrap();
    assert_eq!(db.note(note.id()).unwrap().markdown(), draft.markdown);
    assert!(db.drafts().unwrap().open.is_empty());
}
