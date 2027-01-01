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

/// Write these files and index the folder. Keys come back in the same order.
fn index(db: &mut Database<'_>, root: &Path, files: &[(&str, &str)]) -> Vec<MediaKey> {
    let folder = root.join("media");
    for (name, body) in files {
        fs::write(folder.join(name), body).unwrap();
    }
    let mut library = LibraryIndex::open(db).unwrap();
    let scan = library
        .revision()
        .scan(
            &folder,
            files.iter().map(|(name, _)| {
                Ok(AuthorizedFile {
                    path: folder.join(name),
                    captured: None,
                })
            }),
        )
        .unwrap();
    library.publish(db, scan).unwrap();
    files
        .iter()
        .map(|(name, _)| {
            let mut found = library.local_files(&folder);
            found.find(|(_, path)| path.ends_with(name)).unwrap().0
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

fn keys(rows: &[Row]) -> Vec<Key> {
    rows.iter().map(|row| row.key).collect()
}

fn no_media() -> NoteTarget {
    NoteTarget::General
}

#[test]
fn saving_again_after_a_checkpoint_keeps_one_note_and_no_draft() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let note = create(&db, no_media()).unwrap();
    let mut ids = Vec::new();
    for round in 0..3 {
        checkpoint(&mut db, &note.work, format!("草稿 {round}")).unwrap();
        let rows = list(&db, "").unwrap().rows;
        assert!(matches!(rows[..], [Row { key: Key::Draft(id, _), .. }] if id == note.id));
        let saved = save(&mut db, &note.work, format!("正文 {round}")).unwrap();
        assert!(!saved.copied);
        ids.push(saved.id);
        // Nothing was typed since, and saving twice is harmless.
        assert!(
            !save(&mut db, &note.work, format!("正文 {round}"))
                .unwrap()
                .copied
        );
        assert_eq!(keys(&list(&db, "").unwrap().rows), [Key::Saved(saved.id)]);
    }
    assert_eq!(ids, [note.id; 3]);
    let reopened = open(&db, Key::Saved(note.id)).unwrap();
    assert!(reopened.saved);
    assert_eq!(reopened.text, "正文 2");
}

#[test]
fn a_changed_note_is_kept_apart_and_the_copy_stays_editable() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let id = written(&mut db, no_media(), "原文");
    let mine = open(&db, Key::Saved(id)).unwrap();
    let other = open(&db, Key::Saved(id)).unwrap();
    assert!(!save(&mut db, &other.work, "别处".into()).unwrap().copied);
    let copy = save(&mut db, &mine.work, "这里".into()).unwrap();
    assert!(copy.copied && copy.id != id);
    checkpoint(&mut db, &mine.work, "这里 2".into()).unwrap();
    let again = save(&mut db, &mine.work, "这里 3".into()).unwrap();
    assert_eq!((again.id, again.copied), (copy.id, false));
    let rows = list(&db, "").unwrap().rows;
    assert_eq!(keys(&rows), [Key::Saved(copy.id), Key::Saved(id)]);
    assert_eq!([rows[0].conflict, rows[1].conflict], [true, false]);
    assert_eq!(open(&db, Key::Saved(id)).unwrap().text, "别处");
}

#[test]
fn an_interrupted_edit_replaces_its_saved_row_and_reopens_from_either_key() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let old = written(&mut db, no_media(), "旧的 alpha");
    let id = written(&mut db, no_media(), "正文 alpha");
    let newest = written(&mut db, no_media(), "最新 beta");
    let edit = open(&db, Key::Saved(id)).unwrap();
    checkpoint(&mut db, &edit.work, "改到一半".into()).unwrap();
    let stale = list(&db, "").unwrap().rows[0].key;
    checkpoint(&mut db, &edit.work, "改到一半了".into()).unwrap();
    drop(edit);

    let rows = list(&db, "").unwrap().rows;
    let draft = rows[0].key;
    assert_eq!(keys(&rows), [draft, Key::Saved(newest), Key::Saved(old)]);
    assert!(matches!(open(&db, stale), Err(DbError::Conflict)));
    for key in [draft, Key::Saved(id)] {
        let opened = open(&db, key).unwrap();
        assert_eq!((opened.text.as_str(), opened.saved), ("改到一半了", false));
    }
    // A search reads saved text only.
    assert_eq!(
        keys(&list(&db, "ALPHA").unwrap().rows),
        [Key::Saved(id), Key::Saved(old)]
    );
    assert!(list(&db, "一半").unwrap().rows.is_empty());

    let recovered = open(&db, Key::Saved(id)).unwrap();
    let saved = save(&mut db, &recovered.work, "改完".into()).unwrap();
    assert_eq!((saved.id, saved.copied), (id, false));
    assert_eq!(list(&db, "").unwrap().rows.len(), 3);
}

#[test]
fn damaged_rows_are_counted_and_hide_nothing_else() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let good = written(&mut db, no_media(), "好的");
    let lost = written(&mut db, no_media(), "丢失");
    let digest = sha("丢失".as_bytes());
    let file = fs::read_dir(f.profile.works_dir().unwrap())
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().contains(&digest))
        .unwrap();
    fs::remove_file(file.path()).unwrap();
    let session = db.session_id();
    for collection in [Collection::Notes, Collection::NoteDrafts] {
        db.commit(
            session,
            &[Change {
                collection,
                key: "broken",
                expected: None,
                value: b"{}",
            }],
        )
        .unwrap();
    }
    let all = list(&db, "").unwrap();
    assert_eq!(keys(&all.rows), [Key::Saved(good)]);
    assert_eq!(all.unavailable, 3);
    assert!(open(&db, Key::Saved(lost)).is_err());
    assert!(open(&db, Key::Saved(good)).is_ok());
}

#[test]
fn a_picture_can_be_read_before_the_first_save_and_after_a_restart() {
    let f = fixture();
    let red = jpeg([250, 10, 20]);
    let digest = sha(&red);
    let text = format!("![图](attachment:{digest})");
    {
        let mut db = Database::open(&f.profile).unwrap();
        let note = create(&db, no_media()).unwrap();
        assert_eq!(picture(&db, &note.work, &digest).unwrap(), None);
        // Not referenced, or not a picture at all.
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
        let shown = picture(&db, &note.work, &digest).unwrap().unwrap();
        let [b, _, r, a] = shown.get_pixel(8, 8).0;
        assert!(r > 200 && b < 60 && a == 255);
        assert_eq!(
            picture(&db, &note.work, "../x").unwrap_err(),
            DbError::Invalid
        );
        // Another note cannot reach it.
        let other = create(&db, no_media()).unwrap();
        assert_eq!(picture(&db, &other.work, &digest).unwrap(), None);
    }
    let mut db = Database::open(&f.profile).unwrap();
    let key = list(&db, "").unwrap().rows[0].key;
    let recovered = open(&db, key).unwrap();
    assert_eq!(recovered.text, text);
    assert!(picture(&db, &recovered.work, &digest).unwrap().is_some());
    save(&mut db, &recovered.work, text).unwrap();
    assert!(picture(&db, &recovered.work, &digest).unwrap().is_some());
}

#[test]
fn links_find_a_present_copy_and_missing_files_stay_known() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let media = f.root.join("media");
    let key = index(
        &mut db,
        &f.root,
        &[
            ("a.mkv", "same"),
            ("b.mkv", "same"),
            ("c.flac", "sound"),
            ("d.jpg", "photo"),
        ],
    );
    let (video, sound, photo) = (sha(b"same"), sha(b"sound"), sha(b"photo"));
    assert_eq!(digest(&db, key[0]).unwrap(), video);
    let kinds: Vec<_> = key.iter().map(|k| place(&db, *k).unwrap().kind).collect();
    assert_eq!(kinds, [Kind::Video, Kind::Video, Kind::Audio, Kind::Photo]);

    let own = NoteTarget::Media(key[1]);
    assert_eq!(locate(&db, Some(&video), &no_media()).unwrap().key, key[0]);
    // The note's own copy wins while it is there.
    assert_eq!(locate(&db, Some(&video), &own).unwrap().key, key[1]);
    fs::remove_file(media.join("b.mkv")).unwrap();
    assert_eq!(locate(&db, Some(&video), &own).unwrap().key, key[0]);

    let gone = locate(&db, None, &own).unwrap();
    assert_eq!((gone.key, gone.path), (key[1], None));
    assert_eq!(locate(&db, None, &no_media()), Err(DbError::Stale));
    let found = locate(&db, Some(&photo), &no_media()).unwrap();
    assert_eq!(found.path, Some(media.join("d.jpg")));
    assert_eq!(
        locate(&db, Some(&"a".repeat(64)), &no_media()),
        Err(DbError::Stale)
    );
    let replaced = MediaKey {
        revision: ContentRevision(99),
        ..key[0]
    };
    assert_eq!(place(&db, replaced), Err(DbError::Stale));

    let text = format!(
        "[a](#p=1,1&media={photo}) [b](#t=1) [c](#t=2&media={sound}) [d](#t=3&media={photo})\n[e](#t=4&media={}) `[f](#t=5&media={video})`",
        "a".repeat(64)
    );
    let order: Vec<_> = related(&db, &text, own)
        .unwrap()
        .into_iter()
        .map(|place| place.key)
        .collect();
    assert_eq!(order, [key[3], key[1], key[2]]);
}

#[test]
fn mentions_cover_bound_linked_and_unsaved_notes_once_each() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let key = index(&mut db, &f.root, &[("a.jpg", "photo"), ("b.mkv", "video")]);
    let link = format!("[1](#p=5,5&media={})", sha(b"photo"));
    let both = written(
        &mut db,
        NoteTarget::Media(key[0]),
        &format!("{link} {link}"),
    );
    let linked = written(&mut db, NoteTarget::Media(key[1]), &link);
    let unlinked = written(&mut db, no_media(), &link);
    written(&mut db, no_media(), &format!("`{link}`"));
    // The current text of an edit counts, not the saved one behind it.
    let edit = open(&db, Key::Saved(unlinked)).unwrap();
    checkpoint(&mut db, &edit.work, "删掉了".into()).unwrap();
    let edit = open(&db, Key::Saved(linked)).unwrap();
    checkpoint(&mut db, &edit.work, format!("改 {link}")).unwrap();
    let fresh = create(&db, no_media()).unwrap();
    checkpoint(&mut db, &fresh.work, link).unwrap();

    let rows = mentions(&db, key[0]).unwrap();
    let ids: Vec<_> = rows
        .iter()
        .map(|row| match row.key {
            Key::Draft(id, _) => (id, true),
            Key::Saved(id) => (id, false),
        })
        .collect();
    assert_eq!(ids, [(fresh.id, true), (linked, true), (both, false)]);
    assert_eq!(rows[2].media, Some(key[0]));

    // Notes about a file survive it leaving the library.
    let loose = MediaKey::loose(key[0].profile, "/x/y.mkv", 1, 1);
    let bound = written(&mut db, NoteTarget::Media(loose), "库外");
    assert_eq!(keys(&mentions(&db, loose).unwrap()), [Key::Saved(bound)]);
}

#[test]
fn a_detached_original_is_offered_until_it_has_been_recovered() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    fs::write(f.profile.works_dir().unwrap().join("lost.md"), "找回").unwrap();
    fs::write(f.profile.works_dir().unwrap().join("bad.md"), [0xff, 0xfe]).unwrap();
    let found = originals(&db).unwrap();
    assert_eq!(found.len(), 1);
    let opened = restore(&mut db, &found[0]).unwrap();
    assert_eq!((opened.text.as_str(), opened.saved), ("找回", false));
    assert!(matches!(
        restore(&mut db, &found[0]),
        Err(DbError::Conflict)
    ));
    assert!(originals(&db).unwrap().is_empty());
}

#[test]
fn export_only_creates_a_new_file_outside_the_profile() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let missing = "b".repeat(64);
    let id = written(
        &mut db,
        no_media(),
        &format!("正文 ![图](attachment:{missing})"),
    );
    let out = f.root.join("note.zip");
    assert_eq!(
        export(&db, id, out.clone()).unwrap(),
        [FrameIssue::Missing(missing)]
    );
    let first = fs::read(&out).unwrap();
    assert_eq!(export(&db, id, out.clone()), Err(DbError::Conflict));
    assert_eq!(fs::read(&out).unwrap(), first);
    let inside = f.profile.root().unwrap().join("note.zip");
    assert_eq!(export(&db, id, inside.clone()), Err(DbError::Invalid));
    assert!(!inside.exists());
    assert!(export(&db, id, "note.zip".into()).is_err());
}

#[test]
fn a_poisoned_draft_reports_stale_instead_of_panicking() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let note = create(&db, no_media()).unwrap();
    let work = note.work.clone();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _held = work.0.lock().unwrap();
        panic!("poison");
    }));
    assert_eq!(
        checkpoint(&mut db, &note.work, "x".into()),
        Err(DbError::Stale)
    );
    assert!(matches!(
        save(&mut db, &note.work, "x".into()),
        Err(DbError::Stale)
    ));
}

#[test]
fn text_and_pictures_survive_a_note_whose_file_was_ruined_outside() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let picture_bytes = jpeg([10, 20, 30]);
    let digest = sha(&picture_bytes);
    let text = format!("正文\n![视频帧](attachment:{digest})\n");
    let note = create(&db, no_media()).unwrap();
    attach(&mut db, &note.work, text.clone(), &picture_bytes).unwrap();
    let id = save(&mut db, &note.work, text.clone()).unwrap().id;
    for entry in fs::read_dir(f.profile.root().unwrap().join("works")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|kind| kind == "md") {
            fs::write(path, "被外部改掉").unwrap();
        }
    }
    let more = format!("{text}新的一行");
    assert!(matches!(
        save(&mut db, &note.work, more.clone()),
        Err(DbError::Corrupt)
    ));
    let copy = save_copy(&mut db, &note.work, more.clone()).unwrap();
    assert!(copy.copied && copy.id != id);
    let reopened = open(&db, Key::Saved(copy.id)).unwrap();
    assert!(reopened.saved);
    assert_eq!(reopened.text, more);
    assert!(picture(&db, &reopened.work, &digest).unwrap().is_some());
    // Later saves stay on the copy.
    let again = save(&mut db, &note.work, "再改".into()).unwrap();
    assert_eq!((again.id, again.copied), (copy.id, false));
}

#[test]
fn notes_of_the_same_name_show_what_follows() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    for text in [
        "# 音频\n\n[01:48](#t=108000) 前奏\n\n- 鼓",
        "# 音频\n[00:34](#t=34000)",
        "# 别的\n字",
    ] {
        written(&mut db, no_media(), text);
    }
    let rows = list(&db, "").unwrap().rows;
    let mut shown: Vec<_> = rows
        .iter()
        .map(|row| (row.title.as_str(), row.excerpt.as_str(), row.twin))
        .collect();
    shown.sort_unstable();
    assert_eq!(
        shown,
        [
            ("别的", "字", false),
            ("音频", "00:34", true),
            ("音频", "01:48 前奏 鼓", true),
        ]
    );
}

#[test]
fn recovered_orphan_inherits_no_old_media_links_or_pictures() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let key = index(&mut db, &f.root, &[("clip.mkv", "video_bytes")]);
    let pic = jpeg([40, 50, 60]);
    let digest = sha(&pic);
    let body = format!("[00:05](#t=5000)\n![图](attachment:{digest})\n");
    let orig = create(&db, NoteTarget::Media(key[0])).unwrap();
    attach(&mut db, &orig.work, body.clone(), &pic).unwrap();
    save(&mut db, &orig.work, body.clone()).unwrap();
    assert!(picture(&db, &orig.work, &digest).unwrap().is_some());

    fs::write(f.profile.works_dir().unwrap().join("orphan.md"), &body).unwrap();
    let found = originals(&db).unwrap();
    assert_eq!(found.len(), 1);
    let recovered = restore(&mut db, &found[0]).unwrap();
    assert_eq!(recovered.target, NoteTarget::General);
    assert_eq!(locate(&db, None, &recovered.target), Err(DbError::Stale));
    assert!(picture(&db, &recovered.work, &digest).unwrap().is_none());
}

#[test]
fn unmatched_media_never_substitutes_same_filename() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let _key = index(&mut db, &f.root, &[("scene.mkv", "real_content")]);
    for old_key in [
        "scene.mkv".to_string(),
        f.root.join("scene.mkv").to_string_lossy().into_owned(),
    ] {
        let unmatched = NoteTarget::Unmatched(old_key);
        assert_eq!(locate(&db, None, &unmatched), Err(DbError::Stale));
        assert!(related(&db, "[00:01](#t=1)", unmatched).unwrap().is_empty());
    }
    let wrong_digest = "9".repeat(64);
    assert_eq!(
        locate(&db, Some(&wrong_digest), &no_media()),
        Err(DbError::Stale)
    );
    assert!(
        related(
            &db,
            &format!("[00:01](#t=1&media={wrong_digest})"),
            no_media()
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn export_distinguishes_missing_and_damaged_attachments_and_keeps_note_intact() {
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let (good_jpg, bad_jpg) = (jpeg([1, 2, 3]), jpeg([4, 5, 6]));
    let (good, bad, missing) = (sha(&good_jpg), sha(&bad_jpg), "c".repeat(64));
    let body = format!(
        "原文仍在\n![好](attachment:{good})\n![坏](attachment:{bad})\n![缺](attachment:{missing})\n"
    );
    let note = create(&db, no_media()).unwrap();
    attach(&mut db, &note.work, body.clone(), &good_jpg).unwrap();
    attach(&mut db, &note.work, body.clone(), &bad_jpg).unwrap();
    let id = save(&mut db, &note.work, body.clone()).unwrap().id;
    let mut corrupted = false;
    for entry in fs::read_dir(f.profile.works_dir().unwrap()).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains(&bad))
        {
            fs::write(&path, b"corrupted").unwrap();
            corrupted = true;
        }
    }
    assert!(corrupted);
    let issues = export(&db, id, f.root.join("mixed.zip")).unwrap();
    assert!(issues.contains(&FrameIssue::Damaged(bad)));
    assert!(issues.contains(&FrameIssue::Missing(missing)));
    assert_eq!(issues.len(), 2);
    assert_eq!(open(&db, Key::Saved(id)).unwrap().text, body);
}

#[test]
#[ignore = "benchmark"]
fn bench_store_workloads() {
    use std::time::Instant;
    let f = fixture();
    let mut db = Database::open(&f.profile).unwrap();
    let files: Vec<_> = (0..20)
        .map(|i| (format!("clip_{i:02}.mkv"), format!("media_content_{i:02}")))
        .collect();
    let refs: Vec<_> = files
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_str()))
        .collect();
    let keys = index(&mut db, &f.root, &refs);
    let digests: Vec<_> = files.iter().map(|(_, b)| sha(b.as_bytes())).collect();
    let tail = "普通正文行，记录镜头与声音的细节。\n".repeat(400);
    for i in 0..50 {
        let head = if i % 5 == 0 {
            "# 同名笔记".into()
        } else {
            format!("# 笔记 {i}")
        };
        written(
            &mut db,
            NoteTarget::Media(keys[i % keys.len()]),
            &format!("{head}\n第 {i} 篇摘要\n{tail}"),
        );
    }
    let mut rel = (0..500)
        .map(|i| format!("[00:01](#t={i}) "))
        .collect::<String>();
    for i in 0..200 {
        rel.push_str(&format!(
            "[00:02](#t={i}&media={}) ",
            digests[i % digests.len()]
        ));
    }
    fn run<R>(name: &str, mut f: impl FnMut() -> R) {
        std::hint::black_box(f());
        let t = Instant::now();
        for _ in 0..5 {
            std::hint::black_box(f());
        }
        let per = t.elapsed() / 5;
        println!(
            "BENCH {name:<32} {:>8.3} ms ({:>8} us)",
            per.as_secs_f64() * 1000.0,
            per.as_micros()
        );
    }
    let own = NoteTarget::Media(keys[0]);
    run("store_list_50x20k", || list(&db, "").unwrap());
    run("store_related_500bare_200dig", || {
        related(&db, &rel, own.clone()).unwrap()
    });
}
