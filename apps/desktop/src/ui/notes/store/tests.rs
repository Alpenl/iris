use super::*;
use iris_app::resume::ContentRevision;
use iris_data::{
    Profile, ProfileMode,
    db::{Change, Collection},
    library::AuthorizedFile,
};
use std::{fs, io::Cursor};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    profile: Profile,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    fs::create_dir(root.join("media")).unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    Fixture {
        _tmp: tmp,
        root,
        profile,
    }
}

macro_rules! open_db {
    ($f:ident, $db:ident) => {
        let $f = fixture();
        let mut raw_db = Database::open(&$f.profile).unwrap();
        let $db = &mut raw_db;
    };
}

const GENERAL: NoteTarget = NoteTarget::General;

/// Write these files and index the folder. Keys come back in the same order.
fn index(db: &mut Database<'_>, root: &Path, files: &[(&str, &str)]) -> Vec<MediaKey> {
    let folder = root.join("media");
    for (name, body) in files {
        fs::write(folder.join(name), body).unwrap();
    }
    let mut library = LibraryIndex::open(db).unwrap();
    let auth = files.iter().map(|(name, _)| {
        Ok(AuthorizedFile {
            path: folder.join(name),
            captured: None,
        })
    });
    let scan = library.revision().scan(&folder, auth).unwrap();
    library.publish(db, scan).unwrap();
    files
        .iter()
        .map(|(n, _)| {
            library
                .local_files(&folder)
                .find(|(_, p)| p.ends_with(n))
                .unwrap()
                .0
        })
        .collect()
}

fn sha(bytes: &[u8]) -> String {
    hex_encode(&content_sha256(bytes))
}

fn jpeg(color: [u8; 3]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(16, 16, image::Rgb(color)))
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

fn written(db: &mut Database<'_>, target: NoteTarget, text: &str) -> NoteId {
    let note = create(db, target).unwrap();
    save(db, &note.work, text.into()).unwrap().id
}

fn export(db: &Database<'_>, id: NoteId, path: PathBuf) -> Result<Vec<FrameIssue>> {
    Export::selected(&path)?.write(db, &open(db, Key::Saved(id))?.work, || true)
}

fn keys(rows: &[Row]) -> Vec<Key> {
    rows.iter().map(|row| row.key).collect()
}

#[test]
fn saving_again_after_a_checkpoint_keeps_one_note_and_no_draft() {
    open_db!(_f, db);
    let note = create(db, GENERAL).unwrap();
    let mut ids = Vec::new();
    for round in 0..3 {
        checkpoint(db, &note.work, format!("草稿 {round}")).unwrap();
        let rows = list(db, "").unwrap().rows;
        assert!(matches!(rows[..], [Row { key: Key::Draft(id, ..), .. }] if id == note.key.id()));
        let saved = save(db, &note.work, format!("正文 {round}")).unwrap();
        assert!(!saved.copied);
        ids.push(saved.id);
        assert!(
            !save(db, &note.work, format!("正文 {round}"))
                .unwrap()
                .copied
        );
        assert_eq!(keys(&list(db, "").unwrap().rows), [Key::Saved(saved.id)]);
    }
    assert_eq!(ids, [note.key.id(); 3]);
    let reopened = open(db, Key::Saved(note.key.id())).unwrap();
    assert!(reopened.key.saved() && reopened.text == "正文 2");
}

#[test]
fn a_changed_note_is_kept_apart_and_the_copy_stays_editable() {
    open_db!(_f, db);
    let id = written(db, GENERAL, "原文");
    let (mine, other) = (
        open(db, Key::Saved(id)).unwrap(),
        open(db, Key::Saved(id)).unwrap(),
    );
    assert!(!save(db, &other.work, "别处".into()).unwrap().copied);
    let copy = save(db, &mine.work, "这里".into()).unwrap();
    assert!(copy.copied && copy.id != id);
    checkpoint(db, &mine.work, "这里 2".into()).unwrap();
    let again = save(db, &mine.work, "这里 3".into()).unwrap();
    assert_eq!((again.id, again.copied), (copy.id, false));
    let rows = list(db, "").unwrap().rows;
    assert_eq!(keys(&rows), [Key::Saved(copy.id), Key::Saved(id)]);
    assert_eq!([rows[0].conflict, rows[1].conflict], [true, false]);
    assert_eq!(open(db, Key::Saved(id)).unwrap().text, "别处");
}

#[test]
fn two_interrupted_windows_remain_separate_in_history_and_media_mentions() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let media = index(&mut db, &f.root, &[("片段.mp4", "clip")])[0];
    let id = written(&mut db, NoteTarget::Media(media), "共同原稿");
    let one = open(&db, Key::Saved(id)).unwrap();
    let two = open(&db, Key::Saved(id)).unwrap();
    checkpoint(&mut db, &one.work, "第一份草稿".into()).unwrap();
    let first = list(&db, "").unwrap().rows[0].key;
    checkpoint(&mut db, &two.work, "第二份草稿".into()).unwrap();
    let second = list(&db, "").unwrap().rows[0].key;
    drop((one, two, db));

    let mut db = Database::open(&f.profile).unwrap();
    assert_eq!(keys(&list(&db, "").unwrap().rows), [second, first]);
    assert_eq!(keys(&mentions(&db, media).unwrap()), [second, first]);
    assert_eq!(open(&db, Key::Saved(id)).unwrap().text, "共同原稿");
    let edit = open(&db, first).unwrap();
    assert_eq!(edit.text, "第一份草稿");
    save(&mut db, &edit.work, "第一份定稿".into()).unwrap();
    for rows in [list(&db, "").unwrap().rows, mentions(&db, media).unwrap()] {
        assert_eq!(keys(&rows), [second, Key::Saved(id)]);
    }
    assert_eq!(open(&db, Key::Saved(id)).unwrap().text, "第一份定稿");
    assert_eq!(open(&db, second).unwrap().text, "第二份草稿");
}

#[test]
fn an_interrupted_edit_replaces_its_saved_row_and_reopens_from_either_key() {
    open_db!(_f, db);
    let old = written(db, GENERAL, "旧的 alpha");
    let id = written(db, GENERAL, "正文 alpha");
    let newest = written(db, GENERAL, "最新 beta");
    let edit = open(db, Key::Saved(id)).unwrap();
    checkpoint(db, &edit.work, "改到一半".into()).unwrap();
    let stale = list(db, "").unwrap().rows[0].key;
    checkpoint(db, &edit.work, "改到一半了".into()).unwrap();
    drop(edit);

    let rows = list(db, "").unwrap().rows;
    let draft = rows[0].key;
    assert_eq!(keys(&rows), [draft, Key::Saved(newest), Key::Saved(old)]);
    assert!(matches!(open(db, stale), Err(DbError::Conflict)));
    for key in [draft, Key::Saved(id)] {
        let opened = open(db, key).unwrap();
        assert_eq!(
            (opened.text.as_str(), opened.key.saved()),
            ("改到一半了", false)
        );
    }
    assert_eq!(
        keys(&list(db, "ALPHA").unwrap().rows),
        [Key::Saved(id), Key::Saved(old)]
    );
    assert!(list(db, "一半").unwrap().rows.is_empty());

    let recovered = open(db, Key::Saved(id)).unwrap();
    let saved = save(db, &recovered.work, "改完".into()).unwrap();
    assert_eq!((saved.id, saved.copied), (id, false));
    assert_eq!(list(db, "").unwrap().rows.len(), 3);
}

fn work_file(profile: &Profile, needle: &str) -> PathBuf {
    fs::read_dir(profile.works_dir().unwrap())
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().contains(needle))
        .unwrap()
        .path()
}

#[test]
fn damaged_rows_are_counted_and_hide_nothing_else() {
    open_db!(f, db);
    let (good, lost) = (written(db, GENERAL, "好的"), written(db, GENERAL, "丢失"));
    fs::remove_file(work_file(&f.profile, &sha("丢失".as_bytes()))).unwrap();
    let session = db.session_id();
    for collection in [Collection::Notes, Collection::NoteDrafts] {
        let bad = Change {
            collection,
            key: "broken",
            expected: None,
            value: b"{}",
        };
        db.commit(session, &[bad]).unwrap();
    }
    let all = list(db, "").unwrap();
    assert_eq!(
        (keys(&all.rows), all.unavailable),
        (vec![Key::Saved(good)], 3)
    );
    assert!(open(db, Key::Saved(lost)).is_err() && open(db, Key::Saved(good)).is_ok());
}

#[test]
fn a_picture_can_be_read_before_the_first_save_and_after_a_restart() {
    let f = fixture();
    let red = jpeg([250, 10, 20]);
    let digest = sha(&red);
    let text = format!("![图](attachment:{digest})");
    {
        let mut db = Database::open(&f.profile).unwrap();
        let note = create(&db, GENERAL).unwrap();
        assert_eq!(picture(&db, &note.work, &digest).unwrap(), None);
        assert_eq!(
            attach(&mut db, &note.work, "无图".into(), &red),
            Err(DbError::Invalid)
        );
        let fake = format!("![图](attachment:{})", sha(b"text"));
        assert_eq!(
            attach(&mut db, &note.work, fake, b"text"),
            Err(DbError::Corrupt)
        );
        assert!(list(&db, "").unwrap().rows.is_empty());
        attach(&mut db, &note.work, text.clone(), &red).unwrap();
        let [b, _, r, a] = picture(&db, &note.work, &digest)
            .unwrap()
            .unwrap()
            .get_pixel(8, 8)
            .0;
        assert!(r > 200 && b < 60 && a == 255);
        assert_eq!(
            picture(&db, &note.work, "../x").unwrap_err(),
            DbError::Invalid
        );
        let other = create(&db, GENERAL).unwrap();
        assert_eq!(picture(&db, &other.work, &digest).unwrap(), None);
    }
    let mut db = Database::open(&f.profile).unwrap();
    let recovered = open(&db, list(&db, "").unwrap().rows[0].key).unwrap();
    assert_eq!(recovered.text, text);
    assert!(picture(&db, &recovered.work, &digest).unwrap().is_some());
    save(&mut db, &recovered.work, text).unwrap();
    assert!(picture(&db, &recovered.work, &digest).unwrap().is_some());
}

#[test]
fn cross_folder_relink_preserves_the_note_and_rejects_same_name_replacements() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let filename = "同名.mkv";
    let key = index(&mut db, &f.root, &[(filename, "take A")])[0];
    let own = NoteTarget::Media(key);
    let media = digest(&db, key).unwrap();
    let frame = jpeg([60, 10, 220]);
    let image = sha(&frame);
    let body = format!("[起](#t=0) [续](#t=23&media={media})\r\n![原帧](attachment:{image})");
    let note = create(&db, own.clone()).unwrap();
    attach(&mut db, &note.work, body.clone(), &frame).unwrap();
    let id = save(&mut db, &note.work, body.clone()).unwrap().id;
    let mut library = LibraryIndex::open(&db).unwrap();
    let folder = f.root.join("media");
    let old = folder.join(filename);
    let moved = f.root.join("新目录").join(filename);
    fs::create_dir(moved.parent().unwrap()).unwrap();
    fs::rename(&old, &moved).unwrap();
    fs::write(&old, b"take B").unwrap();
    let cancel = iris_base::rt::CancelToken::new();
    assert!(library.resolve_local(&old, &cancel).unwrap().is_none());
    library
        .disconnect(&mut db, library.revision(), &folder)
        .unwrap();
    let file = |path: &Path| AuthorizedFile {
        path: path.into(),
        captured: None,
    };
    assert!(library.preview_relink(key, file(&old)).is_err());
    let preview = library.preview_relink(key, file(&moved)).unwrap();
    fs::write(&moved, b"take C").unwrap();
    assert!(library.confirm_relink(&mut db, preview).is_err());
    for reference in [None, Some(media.as_str())] {
        let absent = locate(&db, reference, &own).unwrap();
        assert_eq!((absent.key, absent.path), (key, None));
    }
    assert_eq!(open(&db, Key::Saved(id)).unwrap().text, body);
    fs::write(&moved, b"take A").unwrap();
    let preview = library.preview_relink(key, file(&moved)).unwrap();
    library.confirm_relink(&mut db, preview).unwrap();
    drop((note, library, db));

    let db = Database::open(&f.profile).unwrap();
    let library = LibraryIndex::open(&db).unwrap();
    let held = library.resolve_local(&moved, &cancel).unwrap().unwrap();
    assert_eq!(held.confirm(&db).unwrap(), key);
    let reopened = open(&db, Key::Saved(id)).unwrap();
    assert_eq!(reopened.text, body);
    assert_eq!(
        db.note(id).unwrap().frame(&db, &image).unwrap(),
        Some(frame)
    );
    let current = locate(&db, None, &reopened.target).unwrap();
    assert_eq!(current.key, key);
    assert_eq!(current.path.as_ref(), Some(&moved));
    assert_eq!(locate(&db, Some(&media), &GENERAL).unwrap(), current);
    assert_eq!(related(&db, &body, own).unwrap(), [current]);
    assert_eq!(keys(&mentions(&db, key).unwrap()), [Key::Saved(id)]);
    assert_eq!(fs::read(old).unwrap(), b"take B");
}

#[test]
fn links_find_a_present_copy_and_missing_files_stay_known() {
    open_db!(f, db);
    let media = f.root.join("media");
    let key = index(
        db,
        &f.root,
        &[
            ("a.mkv", "same"),
            ("b.mkv", "same"),
            ("c.flac", "sound"),
            ("d.jpg", "photo"),
        ],
    );
    let (video, sound, photo) = (sha(b"same"), sha(b"sound"), sha(b"photo"));
    assert_eq!(digest(db, key[0]).unwrap(), video);
    let kinds: Vec<_> = key.iter().map(|k| place(db, *k).unwrap().kind).collect();
    assert_eq!(kinds, [Kind::Video, Kind::Video, Kind::Audio, Kind::Photo]);

    let own = NoteTarget::Media(key[1]);
    assert_eq!(locate(db, Some(&video), &GENERAL).unwrap().key, key[0]);
    assert_eq!(locate(db, Some(&video), &own).unwrap().key, key[1]);
    fs::remove_file(media.join("b.mkv")).unwrap();
    assert_eq!(locate(db, Some(&video), &own).unwrap().key, key[0]);

    let gone = locate(db, None, &own).unwrap();
    assert_eq!((gone.key, gone.path), (key[1], None));
    assert_eq!(locate(db, None, &GENERAL), Err(DbError::Stale));
    assert_eq!(
        locate(db, Some(&photo), &GENERAL).unwrap().path,
        Some(media.join("d.jpg"))
    );
    assert_eq!(
        locate(db, Some(&"a".repeat(64)), &GENERAL),
        Err(DbError::Stale)
    );
    let stale_key = MediaKey {
        revision: ContentRevision(99),
        ..key[0]
    };
    assert_eq!(place(db, stale_key), Err(DbError::Stale));

    let text = format!(
        "[a](#p=1,1&media={photo}) [b](#t=1) [c](#t=2&media={sound}) [d](#t=3&media={photo})\n[e](#t=4&media={}) `[f](#t=5&media={video})`",
        "a".repeat(64)
    );
    let order: Vec<_> = related(db, &text, own)
        .unwrap()
        .into_iter()
        .map(|p| p.key)
        .collect();
    assert_eq!(order, [key[3], key[1], key[2]]);
}

#[test]
fn mentions_cover_bound_linked_and_unsaved_notes_once_each() {
    open_db!(f, db);
    let key = index(db, &f.root, &[("a.jpg", "photo"), ("b.mkv", "video")]);
    let link = format!("[1](#p=5,5&media={})", sha(b"photo"));
    let both = written(db, NoteTarget::Media(key[0]), &format!("{link} {link}"));
    let linked = written(db, NoteTarget::Media(key[1]), &link);
    let unlinked = written(db, GENERAL, &link);
    written(db, GENERAL, &format!("`{link}`"));
    let edit = open(db, Key::Saved(unlinked)).unwrap();
    checkpoint(db, &edit.work, "删掉了".into()).unwrap();
    let edit = open(db, Key::Saved(linked)).unwrap();
    checkpoint(db, &edit.work, format!("改 {link}")).unwrap();
    let fresh = create(db, GENERAL).unwrap();
    checkpoint(db, &fresh.work, link).unwrap();

    let rows = mentions(db, key[0]).unwrap();
    let ids: Vec<_> = rows
        .iter()
        .map(|r| match r.key {
            Key::Draft(id, ..) => (id, true),
            Key::Saved(id) => (id, false),
        })
        .collect();
    assert_eq!(ids, [(fresh.key.id(), true), (linked, true), (both, false)]);
    assert_eq!(rows[2].media, Some(key[0]));

    let loose = MediaKey::loose(key[0].profile, "/x/y.mkv", [1; 32]);
    let bound = written(db, NoteTarget::Media(loose), "库外");
    assert_eq!(keys(&mentions(db, loose).unwrap()), [Key::Saved(bound)]);
}

#[test]
fn a_detached_original_is_offered_until_it_has_been_recovered() {
    open_db!(f, db);
    let works = f.profile.works_dir().unwrap();
    fs::write(works.join("lost.md"), "找回").unwrap();
    fs::write(works.join("bad.md"), [0xff, 0xfe]).unwrap();
    let found = originals(db).unwrap();
    assert_eq!(found.len(), 1);
    let opened = restore(db, &found[0]).unwrap();
    assert_eq!((opened.text.as_str(), opened.key.saved()), ("找回", false));
    assert!(matches!(restore(db, &found[0]), Err(DbError::Conflict)));
    assert!(originals(db).unwrap().is_empty());
}

#[test]
fn export_only_creates_a_new_file_outside_the_profile() {
    open_db!(f, db);
    let missing = "b".repeat(64);
    let id = written(db, GENERAL, &format!("正文 ![图](attachment:{missing})"));
    let out = f.root.join("note.zip");
    assert_eq!(
        export(db, id, out.clone()).unwrap(),
        [FrameIssue::Missing(missing)]
    );
    let first = fs::read(&out).unwrap();
    assert_eq!(export(db, id, out.clone()), Err(DbError::Conflict));
    assert_eq!(fs::read(&out).unwrap(), first);
    let inside = f.profile.root().unwrap().join("note.zip");
    assert_eq!(export(db, id, inside.clone()), Err(DbError::Invalid));
    assert!(!inside.exists() && export(db, id, "note.zip".into()).is_err());
}

#[test]
fn export_rechecks_the_selected_directory_and_exact_saved_revision() {
    open_db!(f, db);
    let id = written(db, GENERAL, "我看到的正文");
    let tab = open(db, Key::Saved(id)).unwrap();
    let folder = f.root.join("export");
    fs::create_dir(&folder).unwrap();
    let out = folder.join("selected.zip");
    let selected = Export::selected(&out).unwrap();
    let peer = open(db, Key::Saved(id)).unwrap();
    save(db, &peer.work, "别的窗口加入的文字".into()).unwrap();
    assert_eq!(selected.write(db, &tab.work, || true), Err(DbError::Stale));
    assert!(!out.exists());
    let copy = save(db, &tab.work, "我的冲突副本".into()).unwrap();
    assert!(copy.copied);
    let result = selected.write(db, &tab.work, || {
        fs::read_dir(&folder).unwrap().next().is_none()
    });
    assert_eq!(result, Err(DbError::Stale));
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);

    // Windows holds the selected directory without FILE_SHARE_DELETE. On
    // Unix the rename succeeds, so the final identity check must reject it.
    let moved = fs::rename(&folder, f.root.join("chosen"));
    #[cfg(windows)]
    assert!(moved.is_err());
    #[cfg(unix)]
    {
        moved.unwrap();
        fs::create_dir(&folder).unwrap();
        assert_eq!(
            selected.write(db, &tab.work, || true),
            Err(DbError::Conflict)
        );
    }
    assert!(!out.exists());
    let next = Export::selected(&out).unwrap();
    fs::write(&out, b"another owner").unwrap();
    assert_eq!(next.write(db, &tab.work, || true), Err(DbError::Conflict));
    assert_eq!(fs::read(&out).unwrap(), b"another owner");
    assert_eq!(db.note(id).unwrap().markdown(), "别的窗口加入的文字");
    assert_eq!(db.note(copy.id).unwrap().markdown(), "我的冲突副本");
}

#[test]
fn a_poisoned_draft_reports_stale_instead_of_panicking() {
    open_db!(_f, db);
    let note = create(db, GENERAL).unwrap();
    let work = note.work.clone();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _held = work.0.lock().unwrap();
        panic!("poison");
    }));
    assert_eq!(checkpoint(db, &note.work, "x".into()), Err(DbError::Stale));
    assert!(matches!(
        save(db, &note.work, "x".into()),
        Err(SaveError {
            error: DbError::Stale,
            kept: None
        })
    ));
}

#[test]
fn text_and_pictures_survive_a_note_whose_file_was_ruined_outside() {
    open_db!(f, db);
    let picture_bytes = jpeg([10, 20, 30]);
    let digest = sha(&picture_bytes);
    let text = format!("正文\n![视频帧](attachment:{digest})\n");
    let note = create(db, GENERAL).unwrap();
    attach(db, &note.work, text.clone(), &picture_bytes).unwrap();
    let id = save(db, &note.work, text.clone()).unwrap().id;
    fs::write(work_file(&f.profile, ".md"), "被外部改掉").unwrap();
    let more = format!("{text}新的一行");
    assert!(matches!(
        save(db, &note.work, more.clone()),
        Err(SaveError {
            error: DbError::Corrupt,
            kept: Some(_)
        })
    ));
    let copy = save_copy(db, &note.work, more.clone()).unwrap();
    assert!(copy.copied && copy.id != id);
    let reopened = open(db, Key::Saved(copy.id)).unwrap();
    assert!(reopened.key.saved() && reopened.text == more);
    assert!(picture(db, &reopened.work, &digest).unwrap().is_some());
    let again = save(db, &note.work, "再改".into()).unwrap();
    assert_eq!((again.id, again.copied), (copy.id, false));
}

#[test]
fn notes_of_the_same_name_show_what_follows() {
    open_db!(_f, db);
    for text in [
        "# 音频\n\n[01:48](#t=108000) 前奏\n\n- 鼓",
        "# 音频\n[00:34](#t=34000)",
        "# 别的\n字",
    ] {
        written(db, GENERAL, text);
    }
    let rows = list(db, "").unwrap().rows;
    let mut shown: Vec<_> = rows
        .iter()
        .map(|r| (r.title.as_str(), r.excerpt.as_str(), r.twin))
        .collect();
    shown.sort_unstable();
    assert_eq!(
        shown,
        [
            ("别的", "字", false),
            ("音频", "00:34", true),
            ("音频", "01:48 前奏 鼓", true)
        ]
    );
}

#[test]
fn recovered_orphan_inherits_no_old_media_links_or_pictures() {
    open_db!(f, db);
    let key = index(db, &f.root, &[("clip.mkv", "video_bytes")]);
    let pic = jpeg([40, 50, 60]);
    let digest = sha(&pic);
    let body = format!("[00:05](#t=5000)\n![图](attachment:{digest})\n");
    let orig = create(db, NoteTarget::Media(key[0])).unwrap();
    attach(db, &orig.work, body.clone(), &pic).unwrap();
    save(db, &orig.work, body.clone()).unwrap();
    assert!(picture(db, &orig.work, &digest).unwrap().is_some());

    fs::write(f.profile.works_dir().unwrap().join("orphan.md"), &body).unwrap();
    let found = originals(db).unwrap();
    assert_eq!(found.len(), 1);
    let recovered = restore(db, &found[0]).unwrap();
    assert_eq!(recovered.target, GENERAL);
    assert_eq!(locate(db, None, &recovered.target), Err(DbError::Stale));
    assert!(picture(db, &recovered.work, &digest).unwrap().is_none());
}

#[test]
fn unmatched_media_never_substitutes_same_filename() {
    open_db!(f, db);
    let _key = index(db, &f.root, &[("scene.mkv", "real_content")]);
    for old_key in [
        "scene.mkv".into(),
        f.root.join("scene.mkv").to_string_lossy().into_owned(),
    ] {
        let unmatched = NoteTarget::Unmatched(old_key);
        assert_eq!(locate(db, None, &unmatched), Err(DbError::Stale));
        assert!(related(db, "[00:01](#t=1)", unmatched).unwrap().is_empty());
    }
    let wrong = "9".repeat(64);
    assert_eq!(locate(db, Some(&wrong), &GENERAL), Err(DbError::Stale));
    assert!(
        related(db, &format!("[00:01](#t=1&media={wrong})"), GENERAL)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn export_distinguishes_missing_and_damaged_attachments_and_keeps_note_intact() {
    open_db!(f, db);
    let (good_jpg, bad_jpg) = (jpeg([1, 2, 3]), jpeg([4, 5, 6]));
    let (good, bad, missing) = (sha(&good_jpg), sha(&bad_jpg), "c".repeat(64));
    let body = format!(
        "原文仍在\n![好](attachment:{good})\n![坏](attachment:{bad})\n![缺](attachment:{missing})\n"
    );
    let note = create(db, GENERAL).unwrap();
    attach(db, &note.work, body.clone(), &good_jpg).unwrap();
    attach(db, &note.work, body.clone(), &bad_jpg).unwrap();
    let id = save(db, &note.work, body.clone()).unwrap().id;
    fs::write(work_file(&f.profile, &bad), b"corrupted").unwrap();
    let issues = export(db, id, f.root.join("mixed.zip")).unwrap();
    assert_eq!(issues.len(), 2);
    assert!(issues.contains(&FrameIssue::Damaged(bad)));
    assert!(issues.contains(&FrameIssue::Missing(missing)));
    assert_eq!(open(db, Key::Saved(id)).unwrap().text, body);
}

#[test]
fn prepared_picture_and_staged_export_run_off_writer_with_cancel_and_revalidation() {
    open_db!(f, db);
    let picture_bytes = jpeg([12, 34, 56]);
    let digest = sha(&picture_bytes);
    let body = format!("正文\n![图](attachment:{digest})\n");
    let note = create(db, GENERAL).unwrap();
    attach(db, &note.work, body.clone(), &picture_bytes).unwrap();
    let id = save(db, &note.work, body).unwrap().id;
    let tab = open(db, Key::Saved(id)).unwrap();

    // Off-writer picture decode respects cancellation and swaps RGBA -> BGRA.
    let prepared_cancelled = prepare_picture(db, &tab.work, &digest).unwrap();
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(
        decode_picture(prepared_cancelled, &cancelled),
        Err(DbError::Stale)
    );
    let prepared = prepare_picture(db, &tab.work, &digest).unwrap();
    let img = decode_picture(prepared, &CancelToken::new())
        .unwrap()
        .unwrap();
    let [b, _, r, a] = img.get_pixel(0, 0).0;
    assert!(b > r && a == 255);

    // Off-writer export staging publishes cleanly when note revision is unchanged.
    let folder = f.root.join("staged_export");
    fs::create_dir(&folder).unwrap();
    let ok_path = folder.join("ok.zip");
    let ok_export = Export::selected(&ok_path).unwrap();
    let prepared_ok = ok_export.prepare(db, &tab.work, || true).unwrap();
    let staged_ok = ok_export.stage(prepared_ok, || true).unwrap();
    assert!(
        ok_export
            .publish(db, staged_ok, || true)
            .unwrap()
            .is_empty()
    );
    assert!(ok_path.is_file());

    // A concurrent save during off-writer staging must fail closed at publish
    // without leaving the target file or scratch files behind.
    let stale_path = folder.join("stale.zip");
    let stale_export = Export::selected(&stale_path).unwrap();
    let prepared_stale = stale_export.prepare(db, &tab.work, || true).unwrap();
    let staged_stale = stale_export.stage(prepared_stale, || true).unwrap();
    let peer = open(db, Key::Saved(id)).unwrap();
    save(db, &peer.work, "并发保存覆盖".into()).unwrap();
    assert_eq!(
        stale_export.publish(db, staged_stale, || true),
        Err(DbError::Conflict)
    );
    assert!(!stale_path.exists());

    // Cancellation during publish must also fail closed with Stale and clean up.
    let latest_tab = open(db, Key::Saved(id)).unwrap();
    let cancelled_path = folder.join("cancelled.zip");
    let cancelled_export = Export::selected(&cancelled_path).unwrap();
    let prepared_cancel = cancelled_export
        .prepare(db, &latest_tab.work, || true)
        .unwrap();
    let staged_cancel = cancelled_export.stage(prepared_cancel, || true).unwrap();
    assert_eq!(
        cancelled_export.publish(db, staged_cancel, || false),
        Err(DbError::Stale)
    );
    assert!(!cancelled_path.exists());
    let entries: Vec<_> = fs::read_dir(&folder).unwrap().collect();
    assert_eq!(entries.len(), 1);
}

#[test]
fn revert_discards_checkpoint_and_save_copy_and_retire_unblocks_damaged_note() {
    let f = fixture();
    let id = {
        let mut db = Database::open(&f.profile).unwrap();
        let id = written(&mut db, GENERAL, "原始正文");
        let tab = open(&db, Key::Saved(id)).unwrap();
        checkpoint(&mut db, &tab.work, "临时草稿改动".into()).unwrap();
        assert!(matches!(list(&db, "").unwrap().rows[0].key, Key::Draft(..)));
        id
    };

    // Read-only revert reloads saved text without mutating the database.
    {
        let mut ro = Database::open_read_only(&f.profile).unwrap();
        let ro_tab = open(&ro, Key::Saved(id)).unwrap();
        let ro_reverted = revert(&mut ro, &ro_tab.work).unwrap();
        assert_eq!(ro_reverted.text, "原始正文");
        assert!(matches!(list(&ro, "").unwrap().rows[0].key, Key::Draft(..)));
    }

    let mut raw_db = Database::open(&f.profile).unwrap();
    let db = &mut raw_db;
    let tab = open(db, Key::Saved(id)).unwrap();

    // Writable revert discards the open checkpoint so reopening does not resurrect it.
    let reverted = revert(db, &tab.work).unwrap();
    assert_eq!(reverted.text, "原始正文");
    assert_eq!(keys(&list(db, "").unwrap().rows), [Key::Saved(id)]);
    assert!(db.drafts().unwrap().open.is_empty());

    // Corrupt the saved note's .md file on disk while keeping a draft checkpoint.
    let edited = open(db, Key::Saved(id)).unwrap();
    checkpoint(db, &edited.work, "抢救中的正文".into()).unwrap();
    let works = f.profile.works_dir().unwrap();
    let original_md = fs::read_dir(&works)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("md"))
        .unwrap();
    fs::write(&original_md, b"externally tampered").unwrap();

    // Revert must fail closed BEFORE discarding the open checkpoint.
    assert_eq!(revert(db, &edited.work).err(), Some(DbError::Corrupt));
    assert_eq!(db.drafts().unwrap().open.len(), 1);

    // save_copy_and_retire saves the recovered copy, retires the damaged index
    // record, preserves the tampered .md file on disk, and unblocks backup.
    let recovered = save_copy_and_retire(db, &edited.work, "抢救后的正文".into()).unwrap();
    assert!(recovered.copied && recovered.retired && recovered.id != id);
    assert_eq!(db.note(recovered.id).unwrap().markdown(), "抢救后的正文");
    assert_eq!(fs::read(&original_md).unwrap(), b"externally tampered");
    assert_eq!(list(db, "").unwrap().unavailable, 0);
    let archive = f.root.join("backup-after-retire");
    fs::create_dir(&archive).unwrap();
    let plan = iris_data::backup::preview_create(db, &archive).unwrap();
    assert_eq!(plan.report().notes, 1);
    assert_eq!(plan.report().damaged_originals, 1);
}

#[test]
#[ignore = "benchmark"]
fn bench_store_workloads() {
    use crate::ui::notes::view::tests::bench_run;
    open_db!(f, db);
    let files: Vec<_> = (0..20)
        .map(|i| (format!("clip_{i:02}.mkv"), format!("media_content_{i:02}")))
        .collect();
    let refs: Vec<_> = files
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_str()))
        .collect();
    let keys = index(db, &f.root, &refs);
    let digests: Vec<_> = files.iter().map(|(_, b)| sha(b.as_bytes())).collect();
    let tail = "普通正文行，记录镜头与声音的细节。\n".repeat(400);
    for i in 0..50 {
        let head = if i % 5 == 0 {
            "# 同名笔记".into()
        } else {
            format!("# 笔记 {i}")
        };
        let target = NoteTarget::Media(keys[i % keys.len()]);
        written(db, target, &format!("{head}\n第 {i} 篇摘要\n{tail}"));
    }
    let mut rel: String = (0..500).map(|i| format!("[00:01](#t={i}) ")).collect();
    for i in 0..200 {
        rel.push_str(&format!(
            "[00:02](#t={i}&media={}) ",
            digests[i % digests.len()]
        ));
    }
    let own = NoteTarget::Media(keys[0]);
    bench_run("BENCH", "store_list_50x20k", 5, || list(db, "").unwrap());
    bench_run("BENCH", "store_related_500bare_200dig", 5, || {
        related(db, &rel, own.clone()).unwrap()
    });
}
