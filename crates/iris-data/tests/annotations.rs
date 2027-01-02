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

fn temp_profile() -> (tempfile::TempDir, Profile) {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    (tmp, profile)
}

fn val(db: &Database<'_>, c: Collection, k: &str) -> Vec<u8> {
    db.get(c, k).unwrap().unwrap().value
}

fn new_draft(db: &Database<'_>, target: NoteTarget, text: &str) -> Draft {
    let mut draft = Draft::new(db, target).unwrap();
    draft.markdown = text.to_owned();
    draft
}

fn save_note(db: &mut Database<'_>, t: NoteTarget, text: &str) -> iris_data::annotations::Note {
    new_draft(db, t, text).save(db).unwrap()
}

fn find_work(profile: &Profile, ext: &str) -> std::path::PathBuf {
    fs::read_dir(profile.works_dir().unwrap())
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|e| e == ext))
        .unwrap()
        .path()
}

fn ch<'a>(c: Collection, key: &'a str, expected: Option<u64>, value: &'a [u8]) -> Change<'a> {
    Change {
        collection: c,
        key,
        expected,
        value,
    }
}

fn sample_jpeg() -> (Vec<u8>, String) {
    let mut image = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(8, 4)
        .write_to(&mut image, image::ImageFormat::Jpeg)
        .unwrap();
    let bytes = image.into_inner();
    let digest = sha(&bytes);
    (bytes, digest)
}

fn zip_entry(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut data = Vec::new();
    zip.by_name(name).unwrap().read_to_end(&mut data).unwrap();
    data
}

#[test]
fn undo_redo_and_filter_use_the_current_cut_and_never_rewrite_media() {
    let (tmp, profile) = temp_profile();
    let original = tmp.path().join("example.jpg");
    fs::write(&original, b"original").unwrap();
    let mut db = Database::open(&profile).unwrap();
    let key = media(&db);
    let (mut left, mut right) = (MarkHistory::default(), MarkHistory::default());
    let empty = db.photo_marks(key).unwrap();
    let mut marks = left.set(&mut db, empty, Mark::Rating(5)).unwrap();
    assert_eq!(
        right.set(&mut db, empty, Mark::Rating(2)).err(),
        Some(DbError::Conflict)
    );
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
    assert!(!restored.value().rejected() && restored.value().color() == Some(ColorLabel::Blue));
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
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let key = media(&db);
    let (mut left, mut right) = (MarkHistory::default(), MarkHistory::default());
    let initial = db.photo_marks(key).unwrap();
    let first = left.set(&mut db, initial, Mark::Rating(3)).unwrap();
    let peer = right.set(&mut db, first, Mark::Rating(2)).unwrap();
    let back = right.set(&mut db, peer, Mark::Rating(3)).unwrap();
    assert_eq!(
        left.set(&mut db, first, Mark::Rating(5)).err(),
        Some(DbError::Conflict)
    );
    let next = left.set(&mut db, back, Mark::Rating(4)).unwrap();
    left.set(&mut db, next, Mark::Rating(5)).unwrap();
    assert_eq!(left.undo(&mut db).unwrap().value().rating(), 4);
    assert_eq!(left.undo(&mut db).unwrap().value().rating(), 3);
    assert_eq!(left.undo(&mut db).err(), Some(DbError::Conflict));
    assert_eq!(db.photo_marks(key).unwrap().value().rating(), 3);
    assert_eq!(left.redo(&mut db).unwrap().value().rating(), 4);
    assert_eq!(left.redo(&mut db).unwrap().value().rating(), 5);
}

#[test]
fn simultaneous_editors_keep_a_conflict_copy_and_recover_a_draft_on_restart() {
    let (tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let note = save_note(&mut db, NoteTarget::General, "初稿");
    let (mut a, mut b) = (note.edit().unwrap(), note.edit().unwrap());
    a.markdown = "窗口一".to_owned();
    b.markdown = "窗口二".to_owned();
    let saved = a.save(&mut db).unwrap();
    let earlier = tmp.path().join("outdated.zip");
    assert_eq!(note.export(&db, &earlier), Err(DbError::Conflict));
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
    assert_eq!(b.save(&mut db).err(), Some(DbError::Stale));
    assert_eq!(db.search_notes("窗口").unwrap().matches.len(), 2);
    assert_eq!(db.note(saved.id()).unwrap().markdown(), "窗口一");
    assert_eq!(db.note(other.id()).unwrap().markdown(), "窗口二");
    let mut recovery = db.drafts().unwrap().open.pop().unwrap();
    assert_eq!(recovery.markdown, "窗口二\r\n未保存文本");
    let mut duplicate = db.drafts().unwrap().open.pop().unwrap();
    assert_eq!(duplicate.checkpoint_id(), recovery.checkpoint_id());
    recovery.markdown.push('甲');
    recovery.checkpoint(&mut db).unwrap();
    duplicate.markdown.push('乙');
    duplicate.checkpoint(&mut db).unwrap();
    assert_ne!(duplicate.checkpoint_id(), recovery.checkpoint_id());
    for edit in [&duplicate, &recovery] {
        assert!(matches!(
            db.latest_checkpoint(edit.id(), edit.checkpoint_id()),
            Ok(iris_data::annotations::Latest::Draft(d)) if d.markdown == edit.markdown
        ));
    }
    let unrelated = save_note(&mut db, NoteTarget::General, "独立作品");
    assert_eq!(
        db.latest_checkpoint(unrelated.id(), recovery.checkpoint_id())
            .err(),
        Some(DbError::Conflict)
    );
    assert_eq!(
        db.latest_checkpoint(unrelated.id(), a.checkpoint_id())
            .err(),
        Some(DbError::Conflict)
    );
    let recovered = db.drafts().unwrap().open;
    assert!(recovered.iter().any(|d| d.markdown.ends_with('甲')));
    assert!(recovered.iter().any(|d| d.markdown.ends_with('乙')));
}

#[test]
fn portable_note_keeps_original_bytes_quoted_text_links_and_verified_jpeg() {
    let (tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let (bytes, digest) = sample_jpeg();
    let uri = "file:///fixture/A.mkv";
    let key = sha(uri.as_bytes());
    let body = format!(
        "# 标题\r\n[时间](#t=1234&media={key})\r\n> 字幕\r\n> 转写\r\n![帧](attachment:{digest})\r\n"
    );
    let mut draft = Draft::import(&db, &key, body.clone(), Some((media(&db), uri))).unwrap();
    assert_eq!(draft.attach(&db, &digest, b"other"), Err(DbError::Corrupt));
    draft.attach(&db, &digest, &bytes).unwrap();
    let note = draft.save(&mut db).unwrap();
    assert_eq!(note.target(), NoteTarget::Media(media(&db)));
    assert_eq!(note.frame(&db, &digest).unwrap().as_ref(), Some(&bytes));
    assert_eq!(note.frame(&db, "../other.jpg"), Err(DbError::Invalid));
    let output = tmp.path().join("selected.zip");
    assert!(note.export(&db, &output).unwrap().is_empty());
    let archive = fs::read(&output).unwrap();
    assert_eq!(note.export(&db, &output), Err(DbError::Conflict));
    assert_eq!(fs::read(&output).unwrap(), archive);
    assert_eq!(zip_entry(&archive, "original.md"), body.as_bytes());
    assert_eq!(
        zip_entry(&archive, "note.md"),
        References::read(&body).portable(None).as_bytes()
    );
    assert_eq!(
        zip_entry(&archive, &format!("attachments/{digest}.jpg")),
        bytes
    );
    let other_src = Some((media(&db), "file:///fixture/B.mkv"));
    let unmatched = Draft::import(&db, &key, body.clone(), other_src)
        .unwrap()
        .save(&mut db)
        .unwrap();
    assert_eq!(unmatched.target(), NoteTarget::Unmatched(key));
    let missing_zip = tmp.path().join("missing.zip");
    assert_eq!(
        unmatched.export(&db, &missing_zip).unwrap(),
        [FrameIssue::Missing(digest.clone())]
    );
    assert_eq!(unmatched.markdown(), body);
    let attachment = find_work(&profile, "jpg");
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
    assert!(report.contains(&digest) && report.contains("Damaged") && !report.contains(uri));
    assert!(zip.by_name(&format!("attachments/{digest}.jpg")).is_err());
    assert_eq!(draft.attach(&db, &digest, &bytes), Err(DbError::Corrupt));
    assert_eq!(fs::read(&attachment).unwrap(), b"corrupted");
}

#[test]
fn moving_an_export_preserves_its_frames_and_its_own_and_other_media_links() {
    use iris_data::library::{AuthorizedFile, LibraryIndex};
    let (tmp, profile) = temp_profile();
    let folder = tmp.path().canonicalize().unwrap().join("clips");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("same-name.mkv");
    let original = b"first cut";
    fs::write(&path, original).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut library = LibraryIndex::open(&db).unwrap();
    let source = AuthorizedFile {
        path: path.clone(),
        captured: None,
    };
    let scan = library.revision().scan(&folder, [Ok(source)]).unwrap();
    library.publish(&mut db, scan).unwrap();
    let key = library.local_files(&folder).next().unwrap().0;
    let own = sha(original);
    let other = sha(b"other cut");
    let (jpeg, image) = sample_jpeg();
    let body = format!(
        "[开头](#t=0012)\r\n![帧](attachment:{image})\r\n> 字幕\r\n> 转写\r\n[本片](#t=345 \"标题\")\n\
         [另片](#t=789&media={other})\n[位置](#p=5000,6000&media={other})\n\
         `[字面](#t=345)`\n    [纪要](#t=0012)\n![重复](attachment:{image})"
    );
    let mut draft = new_draft(&db, NoteTarget::Media(key), &body);
    draft.attach(&db, &image, &jpeg).unwrap();
    let saved = draft.save(&mut db).unwrap();
    let mut fork = saved.edit().unwrap();
    draft.markdown.push_str("\n甲的版本");
    draft.save(&mut db).unwrap();
    fork.markdown.push_str("\n乙的版本");
    let copy = fork.save(&mut db).unwrap();
    assert_eq!(copy.conflict_of(), Some(saved.id()));
    drop(db);
    drop(profile);

    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let db = Database::open_current(&profile).unwrap();
    let copy = db.note(copy.id()).unwrap();
    fs::rename(&path, folder.join("actual.mkv")).unwrap();
    fs::write(&path, b"wrong cut").unwrap();
    let output = tmp.path().join("selected.zip");
    assert!(copy.export(&db, &output).unwrap().is_empty());
    let moved = folder.join("moved.zip");
    fs::rename(output, &moved).unwrap();
    let bytes = fs::read(moved).unwrap();
    assert_eq!(zip_entry(&bytes, "original.md"), fork.markdown.as_bytes());
    let relative = format!("attachments/{image}.jpg");
    assert_eq!(zip_entry(&bytes, &relative), jpeg);
    let portable = String::from_utf8(zip_entry(&bytes, "note.md")).unwrap();
    let expected = fork
        .markdown
        .replace(&format!("attachment:{image}"), &relative)
        .replacen("#t=0012)", &format!("#t=0012&media={own})"), 1)
        .replacen("#t=345 ", &format!("#t=345&media={own} "), 1);
    assert_eq!(portable, expected);
    assert_eq!(
        References::read(&portable).media,
        [
            Some(own.clone()),
            Some(own),
            Some(other.clone()),
            Some(other)
        ]
    );
    assert_eq!(fs::read(path).unwrap(), b"wrong cut");
    assert_eq!(fs::read(folder.join("actual.mkv")).unwrap(), original);
    assert_eq!(db.note(saved.id()).unwrap().markdown(), draft.markdown);
}

#[test]
fn missing_bindings_keep_the_original_timestamps_and_report_their_lines() {
    let (tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let body = format!(
        "开头\r\n[一](#t=12) [二](#t=14)\r[显式](#t=123&media={})\r\n    [纪要](#t=4)\r[三](#t=401)",
        sha(b"other media")
    );
    for (index, target) in [
        NoteTarget::General,
        NoteTarget::Media(media(&db)),
        NoteTarget::Unmatched(sha(b"file:///missing")),
    ]
    .into_iter()
    .enumerate()
    {
        let note = save_note(&mut db, target, &body);
        let output = tmp.path().join(format!("unresolved{index}.zip"));
        assert!(note.export(&db, &output).unwrap().is_empty());
        let bytes = fs::read(output).unwrap();
        assert_eq!(zip_entry(&bytes, "note.md"), body.as_bytes());
        let report: serde_json::Value =
            serde_json::from_slice(&zip_entry(&bytes, "note.json")).unwrap();
        assert_eq!(report["unresolved_time_lines"], serde_json::json!([2, 5]));
    }
}

#[test]
fn external_edits_stop_publication_and_leave_both_texts_recoverable() {
    let (tmp, p) = temp_profile();
    let mut db = Database::open(&p).unwrap();
    let mut draft = new_draft(&db, NoteTarget::General, "original");
    let note = draft.save(&mut db).unwrap();
    let original = find_work(&p, "md");
    fs::write(&original, "external").unwrap();
    draft.markdown = "unsaved".into();
    assert_eq!(draft.save(&mut db).err(), Some(DbError::Corrupt));
    assert_eq!(
        note.export(&db, &tmp.path().join("stale.zip")),
        Err(DbError::Corrupt)
    );
    assert_eq!(fs::read_to_string(&original).unwrap(), "external");
    assert_eq!(db.drafts().unwrap().open[0].markdown, "unsaved");
    assert!(db.recoverable_originals().unwrap().contains(&original));
    let mut detached = db.recover_original(&original).unwrap();
    assert_eq!(detached.markdown, "external");
    let recovered = detached.save(&mut db).unwrap();
    let copy = draft.save_as_copy(&mut db).unwrap();
    assert_eq!(
        (copy.conflict_of(), copy.markdown()),
        (Some(note.id()), "unsaved")
    );
    let search = db.search_notes("EXTERNAL").unwrap();
    assert_eq!(
        (search.unavailable, search.matches),
        (vec![note.id()], vec![recovered.id()])
    );
    assert_eq!(fs::read_to_string(&original).unwrap(), "external");
}

#[test]
fn unknown_fields_and_stale_checkpoints_are_never_silently_overwritten() {
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let mut editor = MarkHistory::default();
    let initial = db.photo_marks(media(&db)).unwrap();
    editor.set(&mut db, initial, Mark::Rating(2)).unwrap();
    let (mark_id, mark) = db.list(Collection::PhotoMarks, "").unwrap().pop().unwrap();
    let unknown = br#"{"rating":2,"color":null,"rejected":false,"versions":[1,0,0],"future":1}"#;
    let mut draft = new_draft(&db, NoteTarget::General, "draft");
    draft.checkpoint(&mut db).unwrap();
    let (cp_id, cp) = db.list(Collection::NoteDrafts, "").unwrap().pop().unwrap();
    let ops = [
        ch(
            Collection::PhotoMarks,
            &mark_id,
            Some(mark.revision),
            unknown,
        ),
        ch(
            Collection::NoteDrafts,
            &cp_id,
            Some(cp.revision),
            br#"{"Future":0}"#,
        ),
    ];
    db.commit(db.session_id(), &ops).unwrap();
    assert_eq!(editor.undo(&mut db).err(), Some(DbError::Corrupt));
    assert_eq!(val(&db, Collection::PhotoMarks, &mark_id), unknown);
    draft.markdown.push_str(" recovered");
    draft.checkpoint(&mut db).unwrap();
    let recovery = db.drafts().unwrap();
    assert_eq!((recovery.damaged_rows, recovery.open.len()), (1, 1));
    assert_eq!(recovery.open[0].markdown, "draft recovered");
    assert_eq!(val(&db, Collection::NoteDrafts, &cp_id), br#"{"Future":0}"#);
}

#[test]
fn document_limits_and_profile_boundaries_preserve_the_last_recoverable_text() {
    let (tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let limit = iris_core::annotations::NOTE_BYTES;
    let mut draft = new_draft(&db, NoteTarget::General, &"📝".repeat(limit / 4));
    draft.checkpoint(&mut db).unwrap();
    draft.markdown.push('a');
    assert_eq!(draft.save(&mut db).err(), Some(DbError::Limit));
    assert_eq!(db.drafts().unwrap().open[0].markdown.len(), limit);
    let foreign = MediaKey {
        profile: ProfileId(db.profile_id() + 1),
        ..media(&db)
    };
    assert_eq!(db.photo_marks(foreign).err(), Some(DbError::Stale));
    assert_eq!(
        Draft::new(&db, NoteTarget::Media(foreign)).err(),
        Some(DbError::Stale)
    );
    draft.markdown.truncate(4);
    let note = draft.save(&mut db).unwrap();
    let output = profile.root().unwrap().join("library-backup.zip");
    assert_eq!(note.export(&db, &output), Err(DbError::Invalid));
    assert!(!output.exists());
    let unrelated = tmp.path().join("unrelated.md");
    fs::write(&unrelated, "untouched").unwrap();
    assert_eq!(
        db.recover_original(&unrelated).err(),
        Some(DbError::Invalid)
    );
}

#[test]
fn a_failed_copy_retains_the_document_identity_and_retry_parent() {
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let original = save_note(&mut db, NoteTarget::General, "原稿");
    let mut draft = original.edit().unwrap();
    draft.markdown.push_str("待保留");
    draft.checkpoint(&mut db).unwrap();
    let revision = draft.revision();
    draft.markdown = "a".repeat(iris_core::annotations::NOTE_BYTES + 1);
    assert_eq!(draft.save_as_copy(&mut db).err(), Some(DbError::Limit));
    assert_eq!(draft.id(), original.id());
    assert_eq!(draft.conflict_of(), None);
    assert_eq!(draft.revision(), revision);
    assert_eq!(db.drafts().unwrap().open[0].markdown, "原稿待保留");
    draft.markdown = "重试的内容".into();
    let copy = draft.save_as_copy(&mut db).unwrap();
    assert_eq!(copy.conflict_of(), Some(original.id()));
    assert_eq!(db.note(original.id()).unwrap().markdown(), "原稿");
    assert!(db.drafts().unwrap().open.is_empty());
}

#[test]
fn withdrawn_grants_preserve_the_selected_draft_and_leave_no_partial_attachments() {
    use iris_core::{annotations::Addition, history::TimeLink};
    use std::cell::Cell;
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = new_draft(&db, NoteTarget::Media(media(&db)), "已保存的草稿");
    draft.checkpoint(&mut db).unwrap();
    let selected = draft.append_target(&db).unwrap();
    let before = db.revision().unwrap();
    let mut other = db.drafts().unwrap().open.pop().unwrap();
    other.markdown.push_str("不应提交");
    assert_eq!(
        other.checkpoint_checked(&mut db, || Err(DbError::Stale)),
        Err(DbError::Stale)
    );
    let at = TimeLink {
        position_ms: 1250,
        media: Some(sha(b"synthetic")),
    };
    // The initial check succeeds. Revocation at the SQLite pre-commit
    // boundary must roll back the new text and the revision counter.
    let started = Cell::new(false);
    let inserted = db.append_note(selected, Addition::Highlight(at.clone()), || {
        (!started.replace(true)).then_some(()).ok_or(DbError::Stale)
    });
    assert_eq!(inserted, Err(DbError::Stale));
    assert_eq!(db.revision().unwrap(), before);
    assert!(draft.append_target(&db) == Ok(selected));

    let root = profile.works_dir().unwrap();
    // Withdraw after staging, before publishing the first immutable file.
    let before_publish = || {
        fs::read_dir(&root)
            .unwrap()
            .next()
            .is_none()
            .then_some(())
            .ok_or(DbError::Stale)
    };
    let frame = Addition::Frame {
        at,
        jpeg: sample_jpeg().0,
    };
    assert_eq!(
        db.append_note(selected, frame, before_publish),
        Err(DbError::Stale)
    );
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    assert_eq!(
        draft.save_checked(&mut db, before_publish).err(),
        Some(DbError::Stale)
    );
    assert_eq!(db.revision().unwrap(), before);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    assert_eq!(db.drafts().unwrap().open[0].markdown, "已保存的草稿");
    assert!(draft.append_target(&db) == Ok(selected));
    assert!(db.search_notes("").unwrap().matches.is_empty());
    draft.save(&mut db).unwrap();
    assert_eq!(db.note(draft.id()).unwrap().markdown(), "已保存的草稿");
}

#[test]
fn replacing_a_staged_export_must_not_delete_the_replacement() {
    let (tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let note = save_note(&mut db, NoteTarget::General, "源文档");
    let exports = tmp.path().canonicalize().unwrap().join("exports");
    fs::create_dir(&exports).unwrap();
    let target = exports.join("new.zip");
    let mut replaced = None;
    let result = note.export_checked(&db, &target, || {
        if let Some(entry) = fs::read_dir(&exports).unwrap().next() {
            let current = entry.unwrap().path();
            fs::rename(&current, exports.join("moved")).unwrap();
            fs::write(&current, b"external").unwrap();
            replaced = Some(current);
            return false;
        }
        true
    });
    assert_eq!(result, Err(DbError::Stale));
    assert!(!target.exists());
    assert_eq!(fs::read(replaced.unwrap()).unwrap(), b"external");
    assert_eq!(db.note(note.id()).unwrap().markdown(), "源文档");
}

#[test]
fn revoked_minutes_cannot_publish_a_detached_copy_or_change_a_saved_note() {
    use iris_core::annotations::Addition;
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let original = save_note(&mut db, NoteTarget::General, "本地原文");
    let target = original.append_target().unwrap();
    let root = profile.works_dir().unwrap();
    let before = db.revision().unwrap();
    let result = db.append_note(target, Addition::Minutes("撤销的纪要".into()), || {
        (fs::read_dir(&root).unwrap().count() == 1)
            .then_some(())
            .ok_or(DbError::Stale)
    });
    assert_eq!(result, Err(DbError::Stale));
    assert_eq!(db.note(original.id()).unwrap().markdown(), "本地原文");
    assert_eq!(db.revision().unwrap(), before);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    assert!(db.recoverable_originals().unwrap().is_empty());

    let original_path = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    // The durable file now exists when the final grant is withdrawn.
    let result = db.append_note(target, Addition::Minutes("最终撤销".into()), || {
        (count_works(&root, "md") == 1)
            .then_some(())
            .ok_or(DbError::Stale)
    });
    assert_eq!(result, Err(DbError::Stale));
    assert_eq!(db.revision().unwrap(), before);
    assert_eq!(fs::read_to_string(&original_path).unwrap(), "本地原文");
    assert!(db.recoverable_originals().unwrap().is_empty());
    assert_eq!(count_works(&root, "md"), 1);

    // A foreign edit of the same pathname is no longer ours to retract.
    let result = db.append_note(
        target,
        Addition::Minutes("未获准的变更".into()),
        || {
            let other = fs::read_dir(&root)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| *p != original_path && p.extension().is_some_and(|v| v == "md"));
            if let Some(path) = other {
                fs::write(path, "外部写入").unwrap();
                return Err(DbError::Stale);
            }
            Ok(())
        },
    );
    assert_eq!(result, Err(DbError::Stale));
    let originals = db.recoverable_originals().unwrap();
    assert_eq!(originals.len(), 1);
    assert_eq!(fs::read_to_string(&originals[0]).unwrap(), "外部写入");
    assert_eq!(db.note(original.id()).unwrap().markdown(), "本地原文");
    assert_eq!(db.revision().unwrap(), before);
}

fn count_works(root: &std::path::Path, ext: &str) -> usize {
    fs::read_dir(root)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|v| v == ext)
        })
        .count()
}

#[test]
fn a_final_refusal_retracts_new_files_only_and_keeps_existing_frames() {
    use iris_core::{annotations::Addition, history::TimeLink};
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let target = NoteTarget::Media(media(&db));
    let mut draft = new_draft(&db, target, "未提交原稿");
    draft.checkpoint(&mut db).unwrap();
    let selected = draft.append_target(&db).unwrap();
    let root = profile.works_dir().unwrap();
    let before = db.revision().unwrap();
    let frame = || Addition::Frame {
        at: TimeLink {
            position_ms: 77,
            media: Some(sha(b"synthetic")),
        },
        jpeg: sample_jpeg().0,
    };
    let no_jpeg = || {
        (count_works(&root, "jpg") == 0)
            .then_some(())
            .ok_or(DbError::Stale)
    };
    assert_eq!(
        db.append_note(selected, frame(), no_jpeg),
        Err(DbError::Stale)
    );
    assert_eq!(count_works(&root, "jpg"), 0);
    let no_md = || {
        (count_works(&root, "md") == 0)
            .then_some(())
            .ok_or(DbError::Stale)
    };
    assert_eq!(
        draft.save_checked(&mut db, no_md).err(),
        Some(DbError::Stale)
    );
    assert_eq!(db.revision().unwrap(), before);
    assert_eq!(count_works(&root, "md"), 0);
    assert!(draft.append_target(&db) == Ok(selected));

    let saved = draft.save(&mut db).unwrap();
    let selected = saved.append_target().unwrap();
    let reject_second_md = || {
        (count_works(&root, "md") == 1)
            .then_some(())
            .ok_or(DbError::Stale)
    };
    assert_eq!(
        db.append_note(selected, frame(), reject_second_md),
        Err(DbError::Stale)
    );
    assert_eq!(
        (count_works(&root, "md"), count_works(&root, "jpg")),
        (1, 0)
    );
    db.append_note(selected, frame(), || Ok(())).unwrap();
    let saved = db.note(saved.id()).unwrap();
    let reject_third_md = || {
        (count_works(&root, "md") == 2)
            .then_some(())
            .ok_or(DbError::Stale)
    };
    assert_eq!(
        db.append_note(saved.append_target().unwrap(), frame(), reject_third_md),
        Err(DbError::Stale)
    );
    assert_eq!(
        (count_works(&root, "md"), count_works(&root, "jpg")),
        (2, 1)
    );
    assert_eq!(
        saved.frame(&db, &sha(&sample_jpeg().0)).unwrap(),
        Some(sample_jpeg().0)
    );
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_redirect_works_or_an_explicit_export() {
    use std::os::unix::fs::symlink;
    let (tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = new_draft(&db, NoteTarget::General, "protected");
    let note = draft.save(&mut db).unwrap();
    let (target, link) = (
        tmp.path().join("elsewhere"),
        tmp.path().join("selected.zip"),
    );
    symlink(&target, &link).unwrap();
    assert_eq!(note.export(&db, &link), Err(DbError::Conflict));
    assert!(!target.exists());
    let (works, saved) = (
        profile.works_dir().unwrap(),
        profile.root().unwrap().join("previous"),
    );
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
    let (tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = new_draft(&db, NoteTarget::Media(media(&db)), "原文");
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
    let bad = frame(vec![1, 2, 3]);
    assert_eq!(
        draft.insert(&mut db, target, offset, bad),
        Err(DbError::Corrupt)
    );
    assert_eq!(draft.markdown, "原文");
    let (bytes, digest) = sample_jpeg();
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
    let att_name = format!("attachments/{digest}.jpg");
    assert_eq!(zip_entry(&fs::read(output).unwrap(), &att_name), bytes);
}

#[test]
fn deliveries_only_commit_the_exact_chosen_revision_and_never_expose_markdown() {
    use iris_core::annotations::Addition;
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let selected = save_note(&mut db, NoteTarget::General, "已有记录");
    let other = save_note(&mut db, NoteTarget::General, "");
    let target = selected.append_target().unwrap();
    let minutes = || Addition::Minutes("[do not seek](#t=9)\n第二行".into());
    let revision = db.append_note(target, minutes(), || Ok(())).unwrap();
    assert_eq!(
        db.append_note(target, minutes(), || Ok(())),
        Err(DbError::Conflict)
    );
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
    let upd_target = updated.append_target().unwrap();
    assert_eq!(
        db.append_note(upd_target, minutes(), || Ok(())),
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
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = new_draft(&db, NoteTarget::Media(media(&db)), "manual");
    let saved = draft.save(&mut db).unwrap();
    let (mut a, mut b) = (saved.edit().unwrap(), saved.edit().unwrap());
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
    db.append_note(target, item(), || Ok(())).unwrap();
    assert_eq!(
        db.append_note(target, item(), || Ok(())),
        Err(DbError::Conflict)
    );
    assert!(a.append_target(&db).is_err());
    assert_eq!(db.note(saved.id()).unwrap().markdown(), "manual");
    let open = db.drafts().unwrap().open;
    assert!(open.iter().any(|d| d.markdown == b.markdown));
    assert!(open.iter().any(|d| d.markdown.starts_with("manual A\n\n")
        && References::read(&d.markdown).times.as_slice() == std::slice::from_ref(&at)));
    let stale = b.append_target(&db).unwrap();
    draft.markdown = "newer".into();
    draft.save(&mut db).unwrap();
    assert_eq!(
        db.append_note(stale, item(), || Ok(())),
        Err(DbError::Conflict)
    );
    assert_eq!(db.note(saved.id()).unwrap().markdown(), "newer");
}

#[test]
fn active_editor_rejects_a_moved_caret_and_keeps_both_sides_of_a_utf8_insert() {
    use iris_core::{annotations::Addition, history::TimeLink};
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = new_draft(&db, NoteTarget::Media(media(&db)), "前后");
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
    assert!(
        draft.markdown.starts_with("前\n\n[00:00](#t=325&") && draft.markdown.ends_with("★\n\n后")
    );
    assert_eq!(
        draft.insert(&mut db, target, 3, item()),
        Err(DbError::Conflict)
    );
    assert_eq!(db.drafts().unwrap().open[0].markdown, draft.markdown);
    let note = draft.save(&mut db).unwrap();
    assert_eq!(db.note(note.id()).unwrap().markdown(), draft.markdown);
    assert!(db.drafts().unwrap().open.is_empty());
}

#[test]
fn filter_marks_batch_scan_preserves_order_and_fail_closed_semantics() {
    use iris_core::annotations::PhotoRatingFilter;
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let pid = ProfileId(db.profile_id());
    let key = |c| MediaKey {
        profile: pid,
        content: ContentId(c),
        revision: ContentRevision(1),
    };

    let candidates: Vec<_> = (1..=80).map(key).collect();
    let mark = |r| {
        format!(r#"{{"rating":{r},"color":"green","rejected":false,"versions":[1,1,0]}}"#)
            .into_bytes()
    };
    let (m5, m2) = (mark(5), mark(2));
    let ops = [
        ch(Collection::PhotoMarks, "1.1", None, &m5),
        ch(
            Collection::PhotoMarks,
            "01.1",
            None,
            b"corrupt-noncanonical",
        ),
        ch(Collection::PhotoMarks, "40.1", None, &m2),
        ch(Collection::PhotoMarks, "75.1", None, &m5),
        ch(Collection::PhotoMarks, "999.1", None, b"{corrupt-unlisted"),
    ];
    db.commit(db.session_id(), &ops).unwrap();

    let filter = PhotoFilter {
        rating: PhotoRatingFilter::AtLeast(4),
        color: PhotoColorFilter::Label(ColorLabel::Green),
        hide_rejected: true,
    };
    assert_eq!(
        db.filter_marks(&candidates, filter).unwrap(),
        [key(1), key(75)]
    );

    for (bad, expected) in [
        (None, DbError::Corrupt),
        (
            Some(MediaKey {
                content: ContentId(0),
                ..key(5)
            }),
            DbError::Invalid,
        ),
        (
            Some(MediaKey {
                profile: ProfileId(pid.0 ^ 1),
                ..key(5)
            }),
            DbError::Stale,
        ),
    ] {
        let mut batch = candidates.clone();
        if let Some(bad) = bad {
            batch[5] = bad;
        }
        batch.push(key(999));
        assert_eq!(db.filter_marks(&batch, filter), Err(expected));
    }
}

#[test]
fn notes_about_and_recover_original_skip_unrelated_files_and_reject_indexed() {
    use iris_data::annotations::Latest;

    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let m1 = media(&db);
    let m2 = MediaKey {
        content: ContentId(m1.content.0 + 1),
        ..m1
    };

    let n1 = save_note(&mut db, NoteTarget::Media(m1), "bound to m1");
    let _n2 = save_note(&mut db, NoteTarget::Media(m2), "bound to m2");

    // Even if m2's file is missing on disk, notes_about(m1, None) skips m2 without reading it.
    let works = profile.works_dir().unwrap();
    let find_note = |body: &str| {
        fs::read_dir(&works)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| fs::read_to_string(p).ok().as_deref() == Some(body))
            .unwrap()
    };
    let (m1_file, m2_file) = (find_note("bound to m1"), find_note("bound to m2"));
    fs::remove_file(&m2_file).unwrap();

    let found = db.notes_about(m1, None).unwrap();
    assert_eq!(found.len(), 1);
    assert!(matches!(&found[0], Latest::Saved(note) if note.id() == n1.id()));

    // Indexed file cannot be recovered as detached original; arbitrary detached .md
    // (including 32-byte non-hex stem + 64-hex digest) can.
    assert_eq!(db.recover_original(&m1_file).err(), Some(DbError::Invalid));
    let detached = works.join("detached-copy.md");
    fs::write(&detached, b"detached text").unwrap();
    let recovered = db.recover_original(&detached).unwrap();
    assert_eq!(recovered.markdown, "detached text");
    let non_hex_32 = works.join(format!(
        "{}-{}.md",
        "NOT-HEX-PREFIX-32-BYTES-LONG!!!!",
        "a".repeat(64)
    ));
    fs::write(&non_hex_32, b"non-hex stem text").unwrap();
    assert_eq!(
        db.recover_original(&non_hex_32).unwrap().markdown,
        "non-hex stem text"
    );
}

#[cfg(unix)]
#[test]
fn publish_immutable_rejects_hard_linked_existing_work_file() {
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let saved = save_note(&mut db, NoteTarget::General, "immutable body");
    let works = profile.works_dir().unwrap();
    let md_path = fs::read_dir(&works)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "md"))
        .unwrap();
    let mut edit = saved.edit().unwrap();
    let alias = _tmp.path().join("hardlink-alias.md");
    fs::hard_link(&md_path, &alias).unwrap();
    assert_eq!(db.note(saved.id()).err(), Some(DbError::Corrupt));
    assert_eq!(edit.save(&mut db).err(), Some(DbError::Corrupt));
    drop(fs::remove_file(&alias));
    assert_eq!(db.note(saved.id()).unwrap().markdown(), "immutable body");
}

#[test]
fn ir040_counterexample_before_commit_rechecks_work_file_stamps_for_save_and_append() {
    use iris_core::annotations::Addition;
    use std::cell::Cell;

    // 1. Draft::save_checked: external replacement of newly published .md in TOCTOU window
    //    between publish_doc and SQLite tx.commit() must abort commit and preserve open draft.
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let mut draft = new_draft(&db, NoteTarget::General, "fresh unsaved body");
    let works = profile.works_dir().unwrap();
    let tampered = Cell::new(false);
    let displaced = _tmp.path().join("displaced-save.md");
    let save_res = draft.save_checked(&mut db, || {
        if !tampered.get()
            && let Some(md) = fs::read_dir(&works)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.extension().is_some_and(|e| e == "md"))
        {
            tampered.set(true);
            fs::rename(&md, &displaced).unwrap();
            fs::write(&md, b"externally tampered before commit").unwrap();
        }
        Ok(())
    });
    assert!(tampered.get(), "hook must trigger after publish_doc");
    assert_eq!(save_res.err(), Some(DbError::Stale));
    assert_eq!(db.drafts().unwrap().open.len(), 1);
    assert_eq!(db.drafts().unwrap().open[0].markdown, "fresh unsaved body");
    assert!(db.search_notes("").unwrap().matches.is_empty());

    // 2. Database::append_note: external replacement of newly published .md in TOCTOU window
    //    must abort commit and keep prior note revision intact.
    let (_tmp2, profile2) = temp_profile();
    let mut db2 = Database::open(&profile2).unwrap();
    let saved = save_note(&mut db2, NoteTarget::General, "original note");
    let works2 = profile2.works_dir().unwrap();
    let orig_md = fs::read_dir(&works2)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "md"))
        .unwrap();
    let target = saved.append_target().unwrap();
    let tampered2 = Cell::new(false);
    let displaced2 = _tmp2.path().join("displaced-append.md");
    let append_res = db2.append_note(target, Addition::Minutes("extra line".into()), || {
        if !tampered2.get()
            && let Some(new_md) = fs::read_dir(&works2)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.extension().is_some_and(|e| e == "md") && p != &orig_md)
        {
            tampered2.set(true);
            fs::rename(&new_md, &displaced2).unwrap();
            fs::write(&new_md, b"tampered append target").unwrap();
        }
        Ok(())
    });
    assert!(
        tampered2.get(),
        "hook must trigger after append publish_doc"
    );
    assert_eq!(append_res, Err(DbError::Stale));
    assert_eq!(db2.note(saved.id()).unwrap().markdown(), "original note");
    assert_eq!(db2.note(saved.id()).unwrap().revision(), saved.revision());

    // 3. Draft::save_checked: tampering with the previous revision's .md in the before_commit
    //    window (after publish_doc and verified_stamp) aborts the commit with Stale.
    let (_tmp_prev, profile_prev) = temp_profile();
    let mut db_prev = Database::open(&profile_prev).unwrap();
    let saved_prev = save_note(&mut db_prev, NoteTarget::General, "original note");
    let works_prev = profile_prev.works_dir().unwrap();
    let orig_prev_md = find_work(&profile_prev, "md");
    let mut edit = saved_prev.edit().unwrap();
    edit.markdown = "edited body".to_owned();
    let tampered_prev = Cell::new(false);
    let displaced_prev = _tmp_prev.path().join("displaced-prev.md");
    let edit_res = edit.save_checked(&mut db_prev, || {
        if !tampered_prev.get()
            && fs::read_dir(&works_prev)
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| {
                    let p = e.path();
                    p.extension().is_some_and(|ext| ext == "md") && p != orig_prev_md
                })
        {
            tampered_prev.set(true);
            fs::rename(&orig_prev_md, &displaced_prev).unwrap();
            fs::write(&orig_prev_md, b"tampered previous doc").unwrap();
        }
        Ok(())
    });
    assert!(tampered_prev.get());
    assert_eq!(edit_res.err(), Some(DbError::Stale));
    // Restore original file so normal control below can read and commit cleanly.
    fs::rename(&displaced_prev, &orig_prev_md).unwrap();
    assert_eq!(
        db_prev.note(saved_prev.id()).unwrap().markdown(),
        "original note"
    );

    // 4. Database::append_note with Addition::Frame: tampering with the newly published .jpg
    //    between publish_immutable and SQLite tx.commit() aborts the commit.
    let (_tmp3, profile3) = temp_profile();
    let mut db3 = Database::open(&profile3).unwrap();
    let m = media(&db3);
    let mut draft3 = new_draft(&db3, NoteTarget::Media(m), "draft with frame");
    draft3.checkpoint(&mut db3).unwrap();
    let draft_target = draft3.append_target(&db3).unwrap();
    let works3 = profile3.works_dir().unwrap();
    let tampered3 = Cell::new(false);
    let displaced3 = _tmp3.path().join("displaced-frame.jpg");
    let frame = Addition::Frame {
        at: iris_core::history::TimeLink {
            position_ms: 1000,
            media: Some(sha(b"synthetic")),
        },
        jpeg: sample_jpeg().0,
    };
    let frame_res = db3.append_note(draft_target, frame, || {
        if !tampered3.get()
            && let Some(jpg) = fs::read_dir(&works3)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.extension().is_some_and(|e| e == "jpg"))
        {
            tampered3.set(true);
            fs::rename(&jpg, &displaced3).unwrap();
            fs::write(&jpg, b"tampered frame bytes").unwrap();
        }
        Ok(())
    });
    assert!(tampered3.get(), "hook must trigger after frame publish");
    assert_eq!(frame_res, Err(DbError::Stale));
    assert_eq!(db3.drafts().unwrap().open[0].markdown, "draft with frame");

    // 5. Normal control: untouched work files commit cleanly in save_checked & append_note.
    let committed = edit.save_checked(&mut db_prev, || Ok(())).unwrap();
    assert_eq!(committed.markdown(), "edited body");
    let append_ok = db_prev
        .append_note(
            committed.append_target().unwrap(),
            Addition::Minutes("clean append".into()),
            || Ok(()),
        )
        .unwrap();
    let reloaded = db_prev.note(committed.id()).unwrap();
    assert_eq!(reloaded.revision(), append_ok);
    assert!(reloaded.markdown().contains("clean append"));
}

#[test]
fn ir046_prepared_picture_and_staged_export_run_off_writer_and_honor_cancel_and_staleness() {
    use iris_base::rt::CancelToken;
    use iris_data::annotations::{PreparedExport, PreparedPicture, StagedExport};
    use std::cell::Cell;

    fn assert_send<T: Send>() {}
    assert_send::<PreparedPicture>();
    assert_send::<PreparedExport>();
    assert_send::<StagedExport>();

    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let (jpeg, digest) = sample_jpeg();
    let body = format!("note body\n\n![frame](attachment:{digest})\n");
    let mut draft = new_draft(&db, NoteTarget::General, &body);
    draft.attach(&db, &digest, &jpeg).unwrap();

    // 1. PreparedPicture: prepare on writer, decode off-writer with CancelToken.
    let prepared_pic = draft.prepare_picture(&db, &digest).unwrap();
    let cancelled_pic = draft.prepare_picture(&db, &digest).unwrap();
    let missing_pic = draft.prepare_picture(&db, &sha(b"absent")).unwrap();
    let saved = draft.save(&mut db).unwrap();

    // Decode succeeds with active token; missing returns Ok(None); cancelled returns Stale.
    let live = CancelToken::new();
    let img = prepared_pic.decode(&live).unwrap().unwrap();
    assert!(img.width() > 0 && img.height() > 0);
    assert!(missing_pic.decode(&live).unwrap().is_none());
    let revoked = CancelToken::new();
    revoked.cancel();
    assert_eq!(cancelled_pic.decode(&revoked).err(), Some(DbError::Stale));

    // 2. PreparedExport -> StagedExport -> publish:
    //    (a) Cancel mid-stage leaves zero temp files and zero destination ZIP.
    let out_dir = tempfile::tempdir().unwrap();
    let out_root = out_dir.path().canonicalize().unwrap();
    let cancel_zip = out_root.join("cancelled.zip");
    let prepared_cancel = saved.prepare_export(&db, &cancel_zip).unwrap();
    let calls = Cell::new(0usize);
    assert_eq!(
        prepared_cancel
            .stage(|| {
                let n = calls.get();
                calls.set(n + 1);
                n == 0
            })
            .err(),
        Some(DbError::Stale)
    );
    assert_eq!(fs::read_dir(&out_root).unwrap().count(), 0);

    //    (b) Dropping StagedExport without publish cleans up scratch file cleanly.
    let dropped_zip = out_root.join("dropped.zip");
    let staged_drop = saved
        .prepare_export(&db, &dropped_zip)
        .unwrap()
        .stage(|| true)
        .unwrap();
    drop(staged_drop);
    assert_eq!(fs::read_dir(&out_root).unwrap().count(), 0);

    //    (c) Normal off-writer stage + publish writes exact valid ZIP with frame attachment.
    let ok_zip = out_root.join("ok.zip");
    let prepared_ok = saved.prepare_export(&db, &ok_zip).unwrap();
    let staged_ok = prepared_ok.stage(|| true).unwrap();
    let issues = staged_ok.publish(&db, || true).unwrap();
    assert!(issues.is_empty());
    let mut archive = zip::ZipArchive::new(Cursor::new(fs::read(&ok_zip).unwrap())).unwrap();
    let mut original = String::new();
    archive
        .by_name("original.md")
        .unwrap()
        .read_to_string(&mut original)
        .unwrap();
    assert_eq!(original, body);
    assert!(
        archive
            .by_name(&format!("attachments/{digest}.jpg"))
            .is_ok()
    );

    //    (d) Stale revision between stage and publish fails with Conflict and leaves no ZIP.
    let stale_zip = out_root.join("stale.zip");
    let staged_stale = saved
        .prepare_export(&db, &stale_zip)
        .unwrap()
        .stage(|| true)
        .unwrap();
    let mut edit = saved.edit().unwrap();
    edit.markdown = "updated revision".to_owned();
    edit.save(&mut db).unwrap();
    assert_eq!(staged_stale.publish(&db, || true), Err(DbError::Conflict));
    assert!(!stale_zip.exists());
}

#[test]
fn ir044_and_ir048_discard_checkpoint_and_retire_damaged_notes_preserve_healthy_data_and_files() {
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();

    // 1. Draft::discard_checkpoint removes only this draft's exact open checkpoint.
    let saved = save_note(&mut db, NoteTarget::General, "saved v1");
    let mut editor_a = saved.edit().unwrap();
    editor_a.markdown = "draft a".to_owned();
    editor_a.checkpoint(&mut db).unwrap();
    let mut editor_b = saved.edit().unwrap();
    editor_b.markdown = "draft b".to_owned();
    editor_b.checkpoint(&mut db).unwrap();
    assert_eq!(db.drafts().unwrap().open.len(), 2);

    editor_a.discard_checkpoint(&mut db).unwrap();
    assert_eq!(editor_a.revision(), None);
    let remaining = db.drafts().unwrap().open;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].checkpoint_id(), editor_b.checkpoint_id());
    // Saved receipt is never removed by discard_checkpoint on a saved draft.
    let mut saved_draft = new_draft(&db, NoteTarget::General, "saved v2");
    let saved2 = saved_draft.save(&mut db).unwrap();
    saved_draft.discard_checkpoint(&mut db).unwrap();
    assert_eq!(saved_draft.revision(), None);
    assert!(db.note(saved2.id()).is_ok());
    assert!(
        db.latest_checkpoint(saved2.id(), saved_draft.checkpoint_id())
            .is_ok()
    );

    // 2. Database::retire_damaged_note refuses healthy notes, retires corrupt note, keeps disk file.
    assert_eq!(db.retire_damaged_note(saved.id()), Err(DbError::Invalid));
    let damaged_md = fs::read_dir(profile.works_dir().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| fs::read_to_string(p).ok().as_deref() == Some("saved v1"))
        .unwrap();
    fs::write(&damaged_md, b"corrupted on disk").unwrap();
    assert_eq!(db.note(saved.id()).err(), Some(DbError::Corrupt));
    assert_eq!(db.retire_damaged_note(saved.id()), Ok(true));
    // Re-retiring absent note returns Ok(false); disk file stays untouched for recovery.
    assert_eq!(db.retire_damaged_note(saved.id()), Ok(false));
    assert_eq!(fs::read(&damaged_md).unwrap(), b"corrupted on disk");
    assert_eq!(db.note(saved2.id()).unwrap().markdown(), "saved v2");

    // 3. Database::retire_all_damaged_notes retires both corrupt index rows (even short prefix keys)
    //    and corrupt work files atomically without touching healthy notes or disk files.
    let healthy = save_note(&mut db, NoteTarget::General, "healthy survivor");
    let broken = save_note(&mut db, NoteTarget::General, "will break");
    let broken_md = fs::read_dir(profile.works_dir().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| fs::read_to_string(p).ok().as_deref() == Some("will break"))
        .unwrap();
    fs::remove_file(&broken_md).unwrap();
    assert_eq!(db.note(broken.id()).err(), Some(DbError::Corrupt));
    // Insert corrupt 1-char hex keys "0".."f" (guaranteed prefix of every healthy note's hex ID)
    // to prove exact-key retirement never wipes healthy notes by prefix collision.
    let session = db.session_id();
    let hex_keys: Vec<String> = (0u8..16).map(|n| format!("{n:x}")).collect();
    let corrupt_ops: Vec<_> = hex_keys
        .iter()
        .map(|k| ch(Collection::Notes, k, None, b"not-json"))
        .collect();
    db.commit(session, &corrupt_ops).unwrap();
    // Retire all damaged notes: removes `broken` + all 16 corrupt index rows, keeps `saved2` & `healthy`.
    assert_eq!(db.retire_all_damaged_notes(), Ok(17));
    assert_eq!(db.note(broken.id()).err(), Some(DbError::Invalid));
    assert_eq!(db.retire_all_damaged_notes(), Ok(0));
    assert_eq!(db.note(saved2.id()).unwrap().markdown(), "saved v2");
    assert_eq!(
        db.note(healthy.id()).unwrap().markdown(),
        "healthy survivor"
    );
    let search = db.search_notes("").unwrap();
    assert!(search.unavailable.is_empty());
    assert_eq!(search.damaged_index_rows, 0);
    assert_eq!(search.matches.len(), 2);

    // Read-only handle fails closed with ReadOnly.
    drop(db);
    let mut ro = Database::open_read_only(&profile).unwrap();
    assert_eq!(ro.retire_damaged_note(healthy.id()), Err(DbError::ReadOnly));
    assert_eq!(ro.retire_all_damaged_notes(), Err(DbError::ReadOnly));
    assert_eq!(editor_b.discard_checkpoint(&mut ro), Err(DbError::ReadOnly));
}

#[test]
fn ir048_retire_fails_closed_when_works_dir_is_invalid_and_retires_only_when_truly_absent() {
    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let healthy = save_note(&mut db, NoteTarget::General, "must survive invalid works");
    let works = profile.works_dir().unwrap();
    let displaced = profile.root().unwrap().join("works-backup");

    // 1. Replacing `works/` with a non-directory file must fail closed with Invalid
    //    and preserve healthy notes.
    fs::rename(&works, &displaced).unwrap();
    fs::write(&works, b"not a directory").unwrap();
    assert_eq!(db.retire_damaged_note(healthy.id()), Err(DbError::Invalid));
    assert_eq!(db.retire_all_damaged_notes(), Err(DbError::Invalid));
    fs::remove_file(&works).unwrap();
    fs::rename(&displaced, &works).unwrap();
    assert_eq!(
        db.note(healthy.id()).unwrap().markdown(),
        "must survive invalid works"
    );

    // 2. Normal control: when `works/` is truly absent on disk (NotFound), the
    //    indexed note's original is definitively missing and may be retired.
    fs::rename(&works, &displaced).unwrap();
    assert_eq!(db.retire_all_damaged_notes(), Ok(1));
    assert_eq!(db.note(healthy.id()).err(), Some(DbError::Invalid));
}

#[cfg(unix)]
#[test]
fn ir048_retire_fails_closed_on_symlink_or_bad_permissions_without_deleting_healthy_notes() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (_tmp, profile) = temp_profile();
    let mut db = Database::open(&profile).unwrap();
    let healthy = save_note(&mut db, NoteTarget::General, "unix protected note");
    let works = profile.works_dir().unwrap();
    let displaced = profile.root().unwrap().join("works-real");

    // 1. Symlinked `works/` must fail closed (Invalid) for both retire entrypoints.
    fs::rename(&works, &displaced).unwrap();
    symlink(&displaced, &works).unwrap();
    assert_eq!(db.retire_damaged_note(healthy.id()), Err(DbError::Invalid));
    assert_eq!(db.retire_all_damaged_notes(), Err(DbError::Invalid));
    fs::remove_file(&works).unwrap();
    fs::rename(&displaced, &works).unwrap();
    assert_eq!(
        db.note(healthy.id()).unwrap().markdown(),
        "unix protected note"
    );

    // 2. Wrong directory mode (`0o755` instead of `0o700`) must fail closed (ReadOnly)
    //    for both retire entrypoints and leave healthy notes intact.
    fs::set_permissions(&works, fs::Permissions::from_mode(0o755)).unwrap();
    let single_res = db.retire_damaged_note(healthy.id());
    let all_res = db.retire_all_damaged_notes();
    fs::set_permissions(&works, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(single_res, Err(DbError::ReadOnly));
    assert_eq!(all_res, Err(DbError::ReadOnly));
    assert_eq!(
        db.note(healthy.id()).unwrap().markdown(),
        "unix protected note"
    );

    // 3. Unreadable healthy `.md` (`0o000`) inside a valid `0o700` `works/` must also
    //    fail closed (ReadOnly) rather than being retired as corrupt.
    let md = find_work(&profile, "md");
    fs::set_permissions(&md, fs::Permissions::from_mode(0o000)).unwrap();
    let file_single = db.retire_damaged_note(healthy.id());
    let file_all = db.retire_all_damaged_notes();
    fs::set_permissions(&md, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(file_single, Err(DbError::ReadOnly));
    assert_eq!(file_all, Err(DbError::ReadOnly));
    assert_eq!(
        db.note(healthy.id()).unwrap().markdown(),
        "unix protected note"
    );
}
