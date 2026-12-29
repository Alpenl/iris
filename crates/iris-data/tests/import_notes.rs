//! The exact frozen native note and frame layout, in temporary directories.
use iris_core::{
    annotations::NoteTarget,
    library::{ContentId, ContentRevision, MediaKey, ProfileId},
};
use iris_data::{
    Profile, ProfileMode,
    annotations::FrameIssue,
    db::{Database, DbError},
    import::{self, ImportError, Outcome, Status, notes},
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

fn media(profile: &Profile) -> MediaKey {
    MediaKey {
        profile: ProfileId(profile.id()),
        content: ContentId(1),
        revision: ContentRevision(7),
    }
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
    let mut plan = notes::preview(&old, &stem, &db, None).unwrap();
    assert_eq!(plan.target(), NoteTarget::Unmatched(stem.clone()));
    assert_eq!(plan.markdown(), text);
    assert_eq!(
        plan.issues(),
        &[
            FrameIssue::Missing(missing.clone()),
            FrameIssue::Damaged(broken.clone())
        ]
    );
    assert_eq!(plan.write_bytes(), (text.len() + jpeg.len()) as u64);
    assert_eq!(
        plan.source_bytes(),
        plan.write_bytes() + b"broken".len() as u64
    );
    assert!(!profile.root().unwrap().join("works").exists());
    let tx = plan.transaction_id();
    let (outcome, id) = plan.confirm(&mut db, None).unwrap();
    assert_eq!(outcome, Outcome::Imported);
    assert_eq!(
        plan.confirm(&mut db, None),
        Ok((Outcome::AlreadyMatches, id))
    );
    assert_eq!(plan.transaction_id(), tx);
    assert_eq!(plan.write_bytes(), 0);
    assert_eq!(db.revision(), Ok(1));
    assert!(db.drafts().unwrap().open.is_empty());
    drop(db);
    drop(profile);

    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open_current(&profile).unwrap();
    assert_eq!(plan.confirm(&mut db, None), Err(ImportError::TargetChanged));
    let mut retry = notes::preview(&old, &stem, &db, None).unwrap();
    assert_eq!(
        retry.confirm(&mut db, None),
        Ok((Outcome::AlreadyMatches, id))
    );
    let note = db.note(id).unwrap();
    assert_eq!(note.target(), NoteTarget::Unmatched(stem.clone()));
    assert_eq!(note.markdown(), text);
    assert_eq!(note.frame(&db, &image).unwrap(), Some(jpeg));
    assert_eq!(note.frame(&db, &missing).unwrap(), None);
    assert_eq!(note.frame(&db, &broken).unwrap(), None);
    assert_eq!(
        note.export(&db, &tmp.path().join("recovered.zip"))
            .unwrap()
            .len(),
        2
    );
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
    let stem = sha(URI.as_bytes());
    let old = source(tmp.path(), &stem, "[位置](#t=1)");
    let verified = Some((media(&profile), URI));
    let replacement = Some((
        MediaKey {
            revision: ContentRevision(8),
            ..media(&profile)
        },
        URI,
    ));
    let mut plan = notes::preview(&old, &stem, &db, verified).unwrap();
    assert_eq!(plan.target(), NoteTarget::Media(media(&profile)));
    assert_eq!(
        plan.confirm(&mut db, replacement),
        Err(ImportError::TargetChanged)
    );
    let mismatch =
        notes::preview(&old, &stem, &db, Some((media(&profile), "file:///other"))).unwrap();
    assert_eq!(mismatch.target(), NoteTarget::Unmatched(stem.clone()));
    mismatch.cancel();
    assert_eq!(db.revision(), Ok(0));
    let (_, id) = notes::preview(&old, &stem, &db, verified)
        .unwrap()
        .confirm(&mut db, verified)
        .unwrap();
    let mut edit = db.note(id).unwrap().edit().unwrap();
    edit.markdown = "new local".to_owned();
    edit.save(&mut db).unwrap();
    let path = old.join("notes").join(format!("{stem}.md"));
    fs::write(&path, "new source").unwrap();
    let revision = db.revision().unwrap();
    let mut conflict = notes::preview(&old, &stem, &db, verified).unwrap();
    assert_eq!(conflict.status(), Status::Conflict);
    assert_eq!(conflict.note_id(), id);
    assert_eq!(conflict.markdown(), "new source");
    assert_eq!(db.note(conflict.note_id()).unwrap().markdown(), "new local");
    assert_eq!(
        conflict.confirm(&mut db, verified),
        Err(ImportError::Conflict)
    );
    assert_eq!(db.revision(), Ok(revision));
    assert_eq!(db.note(id).unwrap().markdown(), "new local");
    assert_eq!(fs::read_to_string(&path).unwrap(), "new source");

    let parent = tmp.path().join("copy");
    fs::create_dir(&parent).unwrap();
    let independent = Profile::open(&parent, ProfileMode::Normal).unwrap();
    let mut other = Database::open(&independent).unwrap();
    let (_, copy) = notes::preview(&old, &stem, &other, None)
        .unwrap()
        .confirm(&mut other, None)
        .unwrap();
    assert_eq!(other.note(copy).unwrap().markdown(), "new source");
    assert_eq!(db.note(id).unwrap().markdown(), "new local");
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
    let mut unavailable = notes::preview(&old, "notes", &db, None).unwrap();
    fs::write(&frame_path, &image).unwrap();
    assert_eq!(
        unavailable.confirm(&mut db, None),
        Err(ImportError::SourceChanged)
    );
    for lock in [
        old.join(".iris-instance.lock"),
        old.join(".iris-profile-restore.lock"),
        old.join("notes/notes.lock"),
        folder.join(".lock"),
    ] {
        let mut plan = notes::preview(&old, "notes", &db, None).unwrap();
        let active = fs::File::options()
            .read(true)
            .write(true)
            .open(lock)
            .unwrap();
        active.try_lock().unwrap();
        assert_eq!(plan.confirm(&mut db, None), Err(ImportError::Busy));
        drop(active);
        assert_eq!(plan.confirm(&mut db, None), Err(ImportError::Expired));
    }
    for path in [frame_path, old.join("notes/notes.md")] {
        let mut plan = notes::preview(&old, "notes", &db, None).unwrap();
        let displaced = tmp.path().join(path.file_name().unwrap());
        fs::rename(&path, &displaced).unwrap();
        fs::copy(&displaced, &path).unwrap();
        assert_eq!(plan.confirm(&mut db, None), Err(ImportError::SourceChanged));
    }
    let mut plan = notes::preview(&old, "notes", &db, None).unwrap();
    fs::write(old.join(".iris-portable-import"), "busy").unwrap();
    assert_eq!(plan.confirm(&mut db, None), Err(ImportError::Unfinished));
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
    let mut first = notes::preview(&old, "notes", &db, None).unwrap();
    let (_, id) = first.confirm(&mut db, None).unwrap();
    assert_eq!(db.note(id).unwrap().frame(&db, &digest).unwrap(), None);
    let revision = db.revision().unwrap();
    let dir = images(&old, "notes");
    fs::write(dir.join(format!("{digest}.jpg")), &jpeg).unwrap();
    let mut repaired = notes::preview(&old, "notes", &db, None).unwrap();
    assert_eq!(repaired.write_bytes(), jpeg.len() as u64);
    assert_eq!(repaired.confirm(&mut db, None), Ok((Outcome::Imported, id)));
    assert_eq!(db.revision(), Ok(revision));
    assert_eq!(
        db.note(id).unwrap().frame(&db, &digest).unwrap(),
        Some(jpeg)
    );
    assert_eq!(db.search_notes("").unwrap().matches, [id]);
    drop(db);
    let reader = Database::open_read_only(&profile).unwrap();
    assert!(matches!(
        notes::preview(&old, "notes", &reader, None),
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
    for stem in ["../notes", "notes.md", "media", &"A".repeat(64)] {
        assert_eq!(
            notes::preview(&old, stem, &db, None).err(),
            Some(ImportError::InvalidSource)
        );
    }
    for bad in [&b"a\0b"[..], b"a\xffb"] {
        fs::write(&path, bad).unwrap();
        assert_eq!(
            notes::preview(&old, "notes", &db, None).err(),
            Some(ImportError::InvalidSource)
        );
    }
    fs::write(&path, "preserve").unwrap();
    fs::hard_link(&path, tmp.path().join("alias")).unwrap();
    assert!(notes::preview(&old, "notes", &db, None).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "preserve");
    assert_eq!(db.revision(), Ok(0));
}

#[test]
fn reimport_never_recreates_an_unavailable_works_directory_during_review() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let old = source(tmp.path(), "notes", "first version");
    let mut plan = notes::preview(&old, "notes", &db, None).unwrap();
    plan.confirm(&mut db, None).unwrap();
    let works = profile.works_dir().unwrap();
    let preserved = tmp.path().join("preserved");
    fs::rename(&works, &preserved).unwrap();
    let revision = db.revision().unwrap();
    assert_eq!(
        notes::preview(&old, "notes", &db, None).err(),
        Some(ImportError::Database(DbError::Corrupt))
    );
    assert!(!works.exists());
    assert_eq!(db.revision(), Ok(revision));
    assert_eq!(preserved.read_dir().unwrap().count(), 1);
}
