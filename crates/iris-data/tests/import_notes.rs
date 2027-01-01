//! The exact frozen native note and frame layout, in temporary directories.
use iris_core::{annotations::NoteTarget, library::MediaKey};
use iris_data::{
    Profile, ProfileMode,
    annotations::FrameIssue,
    db::{Database, DbError},
    import::{self, ImportError, Outcome, Status, notes},
    library::{AuthorizedFile, LibraryIndex},
};
use std::{
    collections::BTreeMap,
    fs,
    io::Cursor,
    path::{Path, PathBuf},
};

const URI: &str = "file:///synthetic/clip.mkv";

fn sha(bytes: &[u8]) -> String {
    iris_base::text::hex_encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

fn source(parent: &Path, stem: &str, text: &str) -> PathBuf {
    let old = parent.join("selected");
    let notes = old.join("notes");
    fs::create_dir_all(&notes).unwrap();
    for lock in [".iris-instance.lock", ".iris-profile-restore.lock"] {
        fs::write(old.join(lock), []).unwrap();
    }
    fs::write(old.join("settings.conf"), b"seek_step=3\nprivacy_mode=?\n").unwrap();
    fs::write(notes.join(format!("{stem}.lock")), []).unwrap();
    fs::write(notes.join(format!("{stem}.md")), text).unwrap();
    old
}

fn images(old: &Path, stem: &str) -> PathBuf {
    let base = if stem == "notes" {
        "notes.attachments"
    } else {
        "media.attachments"
    };
    let images = old.join("notes").join(base).join(sha(stem.as_bytes()));
    fs::create_dir_all(&images).unwrap();
    fs::write(images.join(".lock"), []).unwrap();
    images
}

fn frame() -> Vec<u8> {
    let mut image = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(8, 4)
        .write_to(&mut image, image::ImageFormat::Jpeg)
        .unwrap();
    image.into_inner()
}

fn indexed(parent: &Path, db: &mut Database<'_>, bytes: &[u8]) -> (MediaKey, String) {
    let folder = parent.canonicalize().unwrap().join("media");
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("clip #1.mkv");
    fs::write(&path, bytes).unwrap();
    let mut library = LibraryIndex::open(db).unwrap();
    let file = AuthorizedFile {
        path,
        captured: None,
    };
    let scan = library.revision().scan(&folder, [Ok(file)]).unwrap();
    library.publish(db, scan).unwrap();
    let media = library.view().entries().find(|e| e.available).unwrap().key;
    let normalized = folder
        .to_str()
        .unwrap()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    let mut uri = String::from("file:///");
    for byte in normalized.trim_start_matches('/').bytes() {
        if byte.is_ascii_graphic() && !b"\"#%<>?^`{}".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri.push_str("/clip%20%231.mkv");
    (media, uri)
}

fn frozen_link(source: &Path, stem: &str, uri: &str) -> String {
    let folder = if stem == "notes" {
        "notes.attachments"
    } else {
        "media.attachments"
    };
    let path = source
        .canonicalize()
        .unwrap()
        .join("notes")
        .join(folder)
        .join(sha(stem.as_bytes()));
    let mut bytes = path.as_os_str().as_encoded_bytes().to_vec();
    bytes.extend_from_slice(uri.as_bytes());
    sha(&bytes)
}

fn contents(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for item in dir.read_dir().unwrap() {
        let path = item.unwrap().path();
        if path.is_dir() {
            found.extend(contents(&path));
        } else {
            found.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    found
}

#[test]
fn broken_preferences_cannot_overwrite_settings_or_prevent_separate_note_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let stem = sha(URI.as_bytes());
    let jpeg = frame();
    let image = sha(&jpeg);
    let missing = "ab".repeat(32);
    let broken = "cd".repeat(32);
    let text = format!(
        "# 原文\r\n> 字幕与转写\r\n[时间](#t=400&media={stem})\r\n![帧](attachment:{image})\r\n![缺](attachment:{missing})\r\n![损](attachment:{broken})\r\n"
    );
    let old = source(tmp.path(), &stem, &text);
    let folder = images(&old, &stem);
    fs::write(folder.join(format!("{image}.jpg")), &jpeg).unwrap();
    fs::write(folder.join(format!("{broken}.jpg")), b"broken").unwrap();
    fs::write(folder.join("ignored.jpg"), b"unreferenced").unwrap();
    let before = contents(&old);
    assert_eq!(
        import::preview(&old, &profile).err(),
        Some(ImportError::InvalidSource)
    );
    assert!(!profile.root().unwrap().join("settings.toml").exists());
    let mut plan = notes::preview(&old, &stem, &db).unwrap();
    assert_eq!(plan.target(), NoteTarget::Unmatched(stem.clone()));
    assert_eq!(plan.markdown(), text);
    let exp_issues = [
        FrameIssue::Missing(missing.clone()),
        FrameIssue::Damaged(broken.clone()),
    ];
    assert_eq!(plan.issues(), &exp_issues);
    assert_eq!(plan.write_bytes(), (text.len() + jpeg.len()) as u64);
    assert_eq!(
        plan.source_bytes(),
        plan.write_bytes() + b"broken".len() as u64
    );
    assert!(!profile.root().unwrap().join("works").exists());
    let tx = plan.transaction_id();
    let (outcome, id) = plan.confirm(&mut db).unwrap();
    assert_eq!(outcome, Outcome::Imported);
    assert_eq!(plan.confirm(&mut db), Ok((Outcome::AlreadyMatches, id)));
    assert_eq!((plan.transaction_id(), plan.write_bytes()), (tx, 0));
    assert_eq!(db.revision(), Ok(1));
    assert!(db.drafts().unwrap().open.is_empty());
    drop(db);
    drop(profile);

    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open_current(&profile).unwrap();
    assert_eq!(plan.confirm(&mut db), Err(ImportError::TargetChanged));
    let mut retry = notes::preview(&old, &stem, &db).unwrap();
    assert_eq!(retry.confirm(&mut db), Ok((Outcome::AlreadyMatches, id)));
    let note = db.note(id).unwrap();
    assert_eq!(note.target(), NoteTarget::Unmatched(stem.clone()));
    assert_eq!(note.markdown(), text);
    assert_eq!(note.frame(&db, &image).unwrap(), Some(jpeg));
    assert_eq!(note.frame(&db, &missing).unwrap(), None);
    assert_eq!(note.frame(&db, &broken).unwrap(), None);
    let zip = tmp.path().join("recovered.zip");
    assert_eq!(note.export(&db, &zip).unwrap().len(), 2);
    assert_eq!(db.search_notes("").unwrap().matches, [id]);
    assert_eq!(profile.works_dir().unwrap().read_dir().unwrap().count(), 2);
    assert_eq!(db.revision(), Ok(1));
    assert_eq!(contents(&old), before);
}

#[test]
fn a_verified_cut_is_rechecked_and_two_edited_versions_remain_separate() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let old_original = source(tmp.path(), &sha(URI.as_bytes()), "[位置](#t=1)");
    let mismatch = notes::preview(&old_original, &sha(URI.as_bytes()), &db).unwrap();
    assert_eq!(
        mismatch.target(),
        NoteTarget::Unmatched(sha(URI.as_bytes()))
    );
    mismatch.cancel();
    assert_eq!(db.revision(), Ok(0));
    let (key, uri) = indexed(tmp.path(), &mut db, b"video");
    let stem = sha(uri.as_bytes());
    let old = source(tmp.path(), &stem, "[位置](#t=1)");
    let mut plan = notes::preview(&old, &stem, &db).unwrap();
    assert_eq!(plan.target(), NoteTarget::Media(key));
    let (_, id) = plan.confirm(&mut db).unwrap();
    let mut edit = db.note(id).unwrap().edit().unwrap();
    edit.markdown = "new local".to_owned();
    edit.save(&mut db).unwrap();
    let path = old.join("notes").join(format!("{stem}.md"));
    fs::write(&path, "new source").unwrap();
    let revision = db.revision().unwrap();
    let mut conflict = notes::preview(&old, &stem, &db).unwrap();
    assert_eq!(
        (conflict.status(), conflict.note_id()),
        (Status::Conflict, id)
    );
    assert_eq!(conflict.markdown(), "new source");
    assert_eq!(db.note(conflict.note_id()).unwrap().markdown(), "new local");
    assert_eq!(conflict.confirm(&mut db), Err(ImportError::Conflict));
    assert_eq!(db.revision(), Ok(revision));
    assert_eq!(db.note(id).unwrap().markdown(), "new local");
    assert_eq!(fs::read_to_string(&path).unwrap(), "new source");

    let mut copy = notes::preview(&old, &stem, &db)
        .unwrap()
        .into_copy(&db)
        .unwrap();
    assert_eq!(copy.copy_of(), Some(id));
    let (_, copied_id) = copy.confirm(&mut db).unwrap();
    assert_ne!(copied_id, id);
    assert_eq!(db.note(copied_id).unwrap().conflict_of(), Some(id));
    assert_eq!(db.note(copied_id).unwrap().markdown(), "new source");
    assert_eq!(db.note(id).unwrap().markdown(), "new local");
    let mut retry = notes::preview(&old, &stem, &db)
        .unwrap()
        .into_copy(&db)
        .unwrap();
    assert_eq!(
        retry.confirm(&mut db),
        Ok((Outcome::AlreadyMatches, copied_id))
    );
    assert_eq!(db.revision(), Ok(revision + 1));
    assert!(db.drafts().unwrap().open.is_empty());

    let parent = tmp.path().join("copy");
    fs::create_dir(&parent).unwrap();
    let independent = Profile::open(&parent, ProfileMode::Normal).unwrap();
    let mut other = Database::open(&independent).unwrap();
    let (_, copy) = notes::preview(&old, &stem, &other)
        .unwrap()
        .confirm(&mut other)
        .unwrap();
    assert_eq!(other.note(copy).unwrap().markdown(), "new source");
    assert_eq!(db.note(id).unwrap().markdown(), "new local");
}

#[test]
fn reviewed_copy_preserves_open_drafts_and_does_not_overwrite_an_edited_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let old = source(tmp.path(), "notes", "first");
    let path = old.join("notes/notes.md");
    let (_, id) = notes::preview(&old, "notes", &db)
        .unwrap()
        .confirm(&mut db)
        .unwrap();
    let mut draft = db.note(id).unwrap().edit().unwrap();
    draft.markdown = "open draft".into();
    draft.checkpoint(&mut db).unwrap();
    fs::write(&path, "second").unwrap();
    let copy = |db: &Database<'_>| {
        notes::preview(&old, "notes", db)
            .unwrap()
            .into_copy(db)
            .unwrap()
    };
    let mut stale = copy(&db);
    let before = db.revision().unwrap();
    fs::write(&path, "third").unwrap();
    assert_eq!(stale.confirm(&mut db), Err(ImportError::SourceChanged));
    assert_eq!(db.revision(), Ok(before));
    let (_, separate) = copy(&db).confirm(&mut db).unwrap();
    let mut edited = db.note(separate).unwrap().edit().unwrap();
    edited.markdown = "local copy".into();
    edited.save(&mut db).unwrap();
    let after = db.revision().unwrap();
    let mut blocked = copy(&db);
    assert_eq!(blocked.status(), Status::Conflict);
    assert_eq!(blocked.confirm(&mut db), Err(ImportError::Conflict));
    assert_eq!(db.revision(), Ok(after));
    assert_eq!(db.note(id).unwrap().markdown(), "first");
    assert_eq!(db.note(separate).unwrap().markdown(), "local copy");
    assert_eq!(db.drafts().unwrap().open[0].markdown, "open draft");
    assert_eq!(fs::read_to_string(path).unwrap(), "third");
}

#[test]
fn source_lock_transaction_text_or_frame_changes_expire_review_and_do_not_create_works() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let image = frame();
    let digest = sha(&image);
    let text = format!("![frame](attachment:{digest})");
    let old = source(tmp.path(), "notes", &text);
    let folder = images(&old, "notes");
    let frame_path = folder.join(format!("{digest}.jpg"));
    let mut unavailable = notes::preview(&old, "notes", &db).unwrap();
    fs::write(&frame_path, &image).unwrap();
    assert_eq!(
        unavailable.confirm(&mut db),
        Err(ImportError::SourceChanged)
    );
    for lock in [
        old.join(".iris-instance.lock"),
        old.join(".iris-profile-restore.lock"),
        old.join("notes/notes.lock"),
        folder.join(".lock"),
    ] {
        let mut plan = notes::preview(&old, "notes", &db).unwrap();
        let active = fs::File::options()
            .read(true)
            .write(true)
            .open(lock)
            .unwrap();
        active.try_lock().unwrap();
        assert_eq!(plan.confirm(&mut db), Err(ImportError::Busy));
        drop(active);
        assert_eq!(plan.confirm(&mut db), Err(ImportError::Expired));
    }
    for path in [frame_path, old.join("notes/notes.md")] {
        let mut plan = notes::preview(&old, "notes", &db).unwrap();
        let displaced = tmp.path().join(path.file_name().unwrap());
        fs::rename(&path, &displaced).unwrap();
        fs::copy(&displaced, &path).unwrap();
        assert_eq!(plan.confirm(&mut db), Err(ImportError::SourceChanged));
    }
    let mut plan = notes::preview(&old, "notes", &db).unwrap();
    fs::write(old.join(".iris-portable-import"), "busy").unwrap();
    assert_eq!(plan.confirm(&mut db), Err(ImportError::Unfinished));
    assert_eq!(db.revision(), Ok(0));
    assert!(!profile.root().unwrap().join("works").exists());
}

#[test]
fn newly_recovered_frame_reuses_its_document_and_never_rewrites_the_database() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let jpeg = frame();
    let digest = sha(&jpeg);
    let old = source(tmp.path(), "notes", &format!("![图](attachment:{digest})"));
    let mut first = notes::preview(&old, "notes", &db).unwrap();
    let (_, id) = first.confirm(&mut db).unwrap();
    assert_eq!(db.note(id).unwrap().frame(&db, &digest).unwrap(), None);
    let revision = db.revision().unwrap();
    let dir = images(&old, "notes");
    fs::write(dir.join(format!("{digest}.jpg")), &jpeg).unwrap();
    let mut repaired = notes::preview(&old, "notes", &db).unwrap();
    assert_eq!(repaired.write_bytes(), jpeg.len() as u64);
    assert_eq!(repaired.confirm(&mut db), Ok((Outcome::Imported, id)));
    assert_eq!(db.revision(), Ok(revision));
    assert_eq!(
        db.note(id).unwrap().frame(&db, &digest).unwrap(),
        Some(jpeg)
    );
    assert_eq!(db.search_notes("").unwrap().matches, [id]);
    drop(db);
    let reader = Database::open_read_only(&profile).unwrap();
    assert!(matches!(
        notes::preview(&old, "notes", &reader),
        Err(ImportError::Database(DbError::ReadOnly))
    ));
}

#[test]
fn corrupt_or_linked_text_and_non_document_stems_are_never_read_as_other_works() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let db = Database::open(&profile).unwrap();
    let old = source(tmp.path(), "notes", "ok");
    let path = old.join("notes/notes.md");
    let bad_err = |s: &str| notes::preview(&old, s, &db).err();
    for stem in ["../notes", "notes.md", "media", &"A".repeat(64)] {
        assert_eq!(bad_err(stem), Some(ImportError::InvalidSource));
    }
    for bad in [&b"a\0b"[..], b"a\xffb"] {
        fs::write(&path, bad).unwrap();
        assert_eq!(bad_err("notes"), Some(ImportError::InvalidSource));
    }
    fs::write(&path, "preserve").unwrap();
    fs::hard_link(&path, tmp.path().join("alias")).unwrap();
    assert!(notes::preview(&old, "notes", &db).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "preserve");
    assert_eq!(db.revision(), Ok(0));
}

#[test]
fn reimport_never_recreates_an_unavailable_works_directory_during_review() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let old = source(tmp.path(), "notes", "first version");
    let mut plan = notes::preview(&old, "notes", &db).unwrap();
    plan.confirm(&mut db).unwrap();
    let works = profile.works_dir().unwrap();
    let preserved = tmp.path().join("preserved");
    fs::rename(&works, &preserved).unwrap();
    let revision = db.revision().unwrap();
    assert_eq!(
        notes::preview(&old, "notes", &db).err(),
        Some(ImportError::Database(DbError::Corrupt))
    );
    assert!(!works.exists());
    assert_eq!(db.revision(), Ok(revision));
    assert_eq!(preserved.read_dir().unwrap().count(), 1);
}

#[test]
fn frozen_asset_path_scoped_links_rebind_on_unique_indexed_media_only() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let (key, uri) = indexed(tmp.path(), &mut db, b"cut one");
    let stem = sha(uri.as_bytes());
    let old = source(tmp.path(), &stem, "");
    let bound = frozen_link(&old, &stem, &uri);
    let wrong = frozen_link(&old, &stem, URI);
    let text = format!(
        "> 字幕和转写\r\n[时间](#t=421&media={bound})\r\n[其他](#t=932&media={wrong})\r\n[位置](#t=142)\r\n"
    );
    fs::write(old.join(format!("notes/{stem}.md")), &text).unwrap();
    let general = frozen_link(&old, "notes", &uri);
    let general_text = format!("[引文](#t=12&media={general})\n");
    source(tmp.path(), "notes", &general_text);
    let original = contents(&old);
    let digest = sha(b"cut one");
    let mut note = notes::preview(&old, &stem, &db).unwrap();
    assert_eq!(note.target(), NoteTarget::Media(key));
    assert_eq!((note.linked_times(), note.unresolved_times()), (1, 1));
    assert_eq!(note.markdown(), text.replace(&bound, &digest));
    let (_, id) = note.confirm(&mut db).unwrap();
    assert_eq!(
        db.note(id).unwrap().markdown(),
        text.replace(&bound, &digest)
    );
    let mut general_note = notes::preview(&old, "notes", &db).unwrap();
    assert_eq!(general_note.target(), NoteTarget::General);
    assert_eq!(
        general_note.markdown(),
        general_text.replace(&general, &digest)
    );
    let (_, general_id) = general_note.confirm(&mut db).unwrap();
    assert_eq!(db.notes_about(key, Some(&digest)).unwrap().len(), 2);
    let mut prior = notes::preview(&old, &stem, &db).unwrap();
    let (other, _) = indexed(tmp.path(), &mut db, b"cut two");
    assert_ne!(other, key);
    let before = db.revision().unwrap();
    assert_eq!(prior.confirm(&mut db), Err(ImportError::TargetChanged));
    let conflict = notes::preview(&old, &stem, &db).unwrap();
    assert_eq!(conflict.target(), NoteTarget::Unmatched(stem));
    assert_eq!(conflict.markdown(), text);
    assert_eq!(conflict.status(), Status::Conflict);
    assert_eq!(
        db.note(general_id).unwrap().markdown(),
        general_text.replace(&general, &digest)
    );
    assert_eq!(db.revision(), Ok(before));
    assert_eq!(contents(&old), original);
}
