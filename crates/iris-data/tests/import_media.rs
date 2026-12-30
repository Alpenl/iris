//! Frozen store fixtures are plain bytes, never an installed player or real profile.
use iris_core::library::{Mark, MediaKey};
use iris_data::{
    Profile, ProfileMode,
    db::Database,
    import::{
        ImportError, Outcome, Status,
        media::{
            Selection::{Favorites, Queue},
            preview,
        },
    },
    library::{AuthorizedFile, LibraryIndex},
    playlist::PlaylistStore,
};
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

fn setup() -> (tempfile::TempDir, PathBuf, Profile) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let old = root.join("portable_data");
    fs::create_dir(&old).unwrap();
    for name in [
        ".iris-instance.lock",
        ".iris-profile-restore.lock",
        "records.lock",
        "queue.lock",
    ] {
        fs::write(old.join(name), []).unwrap();
    }
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    (temp, old, profile)
}

fn register(db: &mut Database<'_>, path: &Path) -> MediaKey {
    let mut library = LibraryIndex::open(db).unwrap();
    let file = AuthorizedFile {
        path: path.into(),
        captured: None,
    };
    let scan = library
        .revision()
        .scan(path.parent().unwrap(), [Ok(file)])
        .unwrap();
    library.publish(db, scan).unwrap();
    library.view().entries().find(|e| e.available).unwrap().key
}

fn record(uri: &str) -> String {
    let hex: String = uri.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{hex}\t1\t42.500\t120.000\n")
}

fn queue(uri: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "version":1, "order":"repeat_all", "items":[
            {"uri":uri,"title":"First","kind":"video"},
            {"uri":uri,"title":"再看","kind":"video"}
        ]
    }))
    .unwrap()
}

fn local(old: &Path, db: &mut Database<'_>) -> (PathBuf, String, MediaKey) {
    let media = old.parent().unwrap().join("library");
    fs::create_dir(&media).unwrap();
    let path = media.join("clip #1.mp4");
    fs::write(&path, b"first cut").unwrap();
    let key = register(db, &path);
    // Independently encode the fixture's known filename, including literal '#'.
    let root = media
        .to_str()
        .unwrap()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    let mut uri = String::from("file:///");
    for byte in root.trim_start_matches('/').bytes() {
        if byte.is_ascii_graphic() && !b"\"#%<>?^`{}".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").unwrap();
        }
    }
    uri.push_str("/clip%20%231.mp4");
    (path, uri, key)
}

#[test]
fn independent_selections_preserve_disconnected_rows_and_repeat_occurrences_after_restart() {
    let (_temp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let (path, uri, key) = local(&old, &mut db);
    let mut library = LibraryIndex::open(&db).unwrap();
    library
        .mark(&mut db, library.revision(), key, Mark::Bookmarked(true))
        .unwrap();
    library
        .disconnect(&mut db, library.revision(), path.parent().unwrap())
        .unwrap();
    fs::remove_file(path).unwrap();
    let records = record(&uri);
    let list = queue(&uri);
    fs::write(old.join("records.tsv"), &records).unwrap();
    fs::write(old.join("queue.json"), &list).unwrap();
    let before = db.revision().unwrap();
    preview(&old, &db, Favorites).unwrap().cancel();
    assert_eq!(db.revision().unwrap(), before);
    let mut favorites = preview(&old, &db, Favorites).unwrap();
    assert_eq!((favorites.items(), favorites.offline()), (1, 1));
    assert_eq!(favorites.confirm(&mut db), Ok(Outcome::Imported));
    assert_eq!(favorites.confirm(&mut db), Ok(Outcome::AlreadyMatches));
    assert_eq!(db.revision().unwrap(), before + 1);
    assert!(PlaylistStore::catalog(&db).unwrap().is_empty());
    let mut selected = preview(&old, &db, Queue).unwrap();
    assert_eq!(
        (selected.items(), selected.offline(), selected.duplicates()),
        (2, 2, 1)
    );
    assert_eq!(selected.confirm(&mut db), Ok(Outcome::Imported));
    drop(db);
    let mut db = Database::open_current(&profile).unwrap();
    for input in [Favorites, Queue] {
        let mut again = preview(&old, &db, input).unwrap();
        assert_eq!(again.status(), Status::AlreadyMatches);
        assert_eq!(again.confirm(&mut db), Ok(Outcome::AlreadyMatches));
    }
    assert_eq!(db.revision().unwrap(), before + 2);
    let entry = LibraryIndex::entry(&db, key).unwrap();
    assert!(entry.favorite && entry.bookmarked && !entry.available);
    let catalog = PlaylistStore::catalog(&db).unwrap();
    assert_eq!(catalog.len(), 1);
    let store = PlaylistStore::open(&db, catalog[0].version.id)
        .unwrap()
        .unwrap();
    let rows = store.list().rows();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].id, rows[1].id);
    assert!(rows.iter().all(|row| row.track.media == key));
    assert_eq!(rows[0].track.title.as_deref(), Some("First"));
    assert_eq!(rows[1].track.title.as_deref(), Some("再看"));
    assert!(store.checkpoint().is_none());
    assert_eq!(
        fs::read(old.join("records.tsv")).unwrap(),
        records.as_bytes()
    );
    assert_eq!(fs::read(old.join("queue.json")).unwrap(), list);
}

#[test]
fn unknown_columns_duplicates_truncation_and_invalid_queue_never_write() {
    let (_temp, old, profile) = setup();
    let db = Database::open(&profile).unwrap();
    let row = record("file:///example.mp4");
    for invalid in [
        row.trim_end().to_owned(),
        row.repeat(2),
        row.replace('\n', "\tfuture=keep\n"),
        row.replace("42.500", "NaN"),
        row.replace('\n', "\twatched=0a\n"),
    ] {
        fs::write(old.join("records.tsv"), invalid).unwrap();
        assert_eq!(
            preview(&old, &db, Favorites).err(),
            Some(ImportError::InvalidSource)
        );
    }
    for invalid in [
        r#"{"version":1,"order":"sequential","items":["#,
        r#"[1,"sequential",[]]"#,
        r#"{"version":1,"order":"sequential","items":[["file:///x","","video"]]}"#,
        r#"{"version":2,"order":"sequential","items":[]}"#,
        r#"{"version":1,"order":"sequential","items":[],"unknown":true}"#,
        r#"{"version":1,"order":"new","items":[]}"#,
        r#"{"version":1,"order":"shuffle","items":[{"uri":"x","title":"","kind":"new"}]}"#,
    ] {
        fs::write(old.join("queue.json"), invalid).unwrap();
        assert_eq!(
            preview(&old, &db, Queue).err(),
            Some(ImportError::InvalidSource)
        );
    }
    assert_eq!(db.revision().unwrap(), 0);
}

#[test]
fn unresolved_favorite_blocks_the_whole_selection_until_both_are_indexed() {
    let (_temp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let (path, uri, first) = local(&old, &mut db);
    let second = path.with_file_name("second.mp4");
    fs::write(&second, b"other cut").unwrap();
    let records = record(&uri) + &record(&uri.replace("clip%20%231.mp4", "second.mp4"));
    fs::write(old.join("records.tsv"), records).unwrap();
    let before = db.revision().unwrap();
    let mut blocked = preview(&old, &db, Favorites).unwrap();
    assert_eq!((blocked.items(), blocked.unmatched()), (2, 1));
    assert_eq!(blocked.confirm(&mut db), Err(ImportError::Conflict));
    assert_eq!(db.revision().unwrap(), before);
    assert!(!LibraryIndex::entry(&db, first).unwrap().favorite);

    let mut library = LibraryIndex::open(&db).unwrap();
    let files = [path.clone(), second].map(|path| {
        Ok(AuthorizedFile {
            path,
            captured: None,
        })
    });
    let scan = library
        .revision()
        .scan(path.parent().unwrap(), files)
        .unwrap();
    library.publish(&mut db, scan).unwrap();
    let before = db.revision().unwrap();
    let mut selection = preview(&old, &db, Favorites).unwrap();
    assert_eq!(selection.confirm(&mut db), Ok(Outcome::Imported));
    assert_eq!(selection.confirm(&mut db), Ok(Outcome::AlreadyMatches));
    assert_eq!(db.revision().unwrap(), before + 1);
    let library = LibraryIndex::open(&db).unwrap();
    assert_eq!(library.view().entries().filter(|e| e.favorite).count(), 2);
}

#[test]
fn replacement_and_never_indexed_paths_cannot_attach_to_a_different_cut() {
    let (_temp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let (path, uri, first) = local(&old, &mut db);
    fs::write(&path, b"second cut").unwrap();
    let second = register(&mut db, &path);
    assert_ne!(first, second);
    let missing = "https://example.invalid/clip.mp4";
    fs::write(old.join("records.tsv"), record(&uri) + &record(missing)).unwrap();
    fs::write(old.join("queue.json"), queue(missing)).unwrap();
    let before = db.revision().unwrap();
    for input in [Favorites, Queue] {
        let mut selection = preview(&old, &db, input).unwrap();
        assert_eq!(selection.status(), Status::Conflict);
        assert_eq!(selection.unmatched(), 2);
        assert_eq!(selection.confirm(&mut db), Err(ImportError::Conflict));
    }
    assert_eq!(db.revision().unwrap(), before);
    assert!(!LibraryIndex::entry(&db, second).unwrap().favorite);
}

#[test]
fn no_op_retries_still_require_the_original_document_and_all_writer_locks() {
    let (_temp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    fs::write(
        old.join("records.tsv"),
        record("file:///clip").replace("\t1\t", "\t0\t"),
    )
    .unwrap();
    fs::write(
        old.join("queue.json"),
        br#"{"version":1,"order":"shuffle","items":[]}"#,
    )
    .unwrap();
    for (selection, name, lock) in [
        (Favorites, "records.tsv", "records.lock"),
        (Queue, "queue.json", "queue.lock"),
    ] {
        let mut empty = preview(&old, &db, selection).unwrap();
        assert_eq!(empty.items(), 0);
        assert_eq!(empty.confirm(&mut db), Ok(Outcome::AlreadyMatches));
        let active = fs::File::options()
            .read(true)
            .write(true)
            .open(old.join(lock))
            .unwrap();
        active.try_lock().unwrap();
        assert_eq!(preview(&old, &db, selection).err(), Some(ImportError::Busy));
        assert_eq!(empty.confirm(&mut db), Err(ImportError::Busy));
        drop(active);
        assert_eq!(empty.confirm(&mut db), Err(ImportError::Expired));
        for file in [name, lock] {
            let mut selected = preview(&old, &db, selection).unwrap();
            let path = old.join(file);
            let saved = path.with_extension("saved");
            fs::rename(&path, &saved).unwrap();
            assert_eq!(
                preview(&old, &db, selection).err(),
                Some(ImportError::Unavailable)
            );
            assert!(!path.exists());
            fs::copy(&saved, &path).unwrap();
            assert_eq!(selected.confirm(&mut db), Err(ImportError::SourceChanged));
            fs::remove_file(saved).unwrap();
        }
    }
    assert_eq!(db.revision().unwrap(), 0);
}

#[test]
fn changed_target_and_local_edits_are_never_overwritten_or_recreated() {
    let (_temp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let (_, uri, key) = local(&old, &mut db);
    fs::write(old.join("records.tsv"), record(&uri)).unwrap();
    fs::write(old.join("queue.json"), queue(&uri)).unwrap();
    let mut stale = preview(&old, &db, Queue).unwrap();
    let mut selected = preview(&old, &db, Favorites).unwrap();
    assert_eq!(selected.confirm(&mut db), Ok(Outcome::Imported));
    assert_eq!(stale.confirm(&mut db), Err(ImportError::TargetChanged));
    let mut fresh = preview(&old, &db, Queue).unwrap();
    assert_eq!(fresh.confirm(&mut db), Ok(Outcome::Imported));
    let mut library = LibraryIndex::open(&db).unwrap();
    library
        .mark(&mut db, library.revision(), key, Mark::Favorite(false))
        .unwrap();
    let id = PlaylistStore::catalog(&db).unwrap()[0].version.id;
    let mut store = PlaylistStore::open(&db, id).unwrap().unwrap();
    store
        .edit(&mut db, |list| {
            list.rename(list.version(), "My edit".into())
        })
        .unwrap();
    let before = db.revision().unwrap();
    for selection in [Favorites, Queue] {
        let mut conflict = preview(&old, &db, selection).unwrap();
        assert_eq!(conflict.status(), Status::Conflict);
        assert_eq!(conflict.confirm(&mut db), Err(ImportError::Conflict));
    }
    assert_eq!(db.revision().unwrap(), before);
    assert!(!LibraryIndex::entry(&db, key).unwrap().favorite);
    assert_eq!(PlaylistStore::catalog(&db).unwrap()[0].name, "My edit");
    store.delete(&mut db).unwrap();
    assert_eq!(
        preview(&old, &db, Queue).unwrap().status(),
        Status::Conflict
    );
    assert!(PlaylistStore::catalog(&db).unwrap().is_empty());
}

#[test]
fn same_named_user_list_is_never_adopted() {
    let (_temp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let (_, uri, key) = local(&old, &mut db);
    fs::write(old.join("queue.json"), queue(&uri)).unwrap();
    PlaylistStore::create(&mut db, "Iris 0.0.67".into(), vec![key.into()]).unwrap();
    let before = db.revision().unwrap();
    let mut preview = preview(&old, &db, Queue).unwrap();
    assert_eq!(preview.confirm(&mut db), Err(ImportError::Conflict));
    assert_eq!(db.revision().unwrap(), before);
    assert_eq!(PlaylistStore::catalog(&db).unwrap()[0].rows, 1);
}

fn original_marks(uri: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        (uri): {"rating":4, "color":"green", "rejected":true,
                "markers":{"b":{"id":"b","position_ms":"1234","label":"第二","color":"gray"},
                           "a":{"id":"a","position_ms":"1234","label":"第一","color":null}}}
    }))
    .unwrap()
}

#[test]
fn import_old_annotations_and_folder_rules_once_and_preserve_originals() {
    use iris_core::{
        annotations::PhotoMarks,
        history::{ColorLabel, FolderSkip},
    };
    use iris_data::{db::Collection, import::media::Selection::*, library::folders};
    let (_temp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let (path, uri, key) = local(&old, &mut db);
    let directory = path.parent().unwrap();
    let records = original_marks(&uri);
    let rules = serde_json::to_vec(&serde_json::json!({"version":1,"folders":{
        (directory.to_str().unwrap()):{"intro_seconds":24,"outro_seconds":51}
    }}))
    .unwrap();
    for (selection, name, data) in [
        (Annotations, "annotations", &records),
        (FolderSkips, "folder-skips", &rules),
    ] {
        let p = old.join(format!("{name}.json"));
        fs::write(p.with_extension("lock"), []).unwrap();
        fs::write(&p, data).unwrap();
        let before = db.revision().unwrap();
        let plan = preview(&old, &db, selection).unwrap();
        assert_eq!(plan.status(), Status::Ready);
        assert_eq!(plan.items(), 1);
        plan.cancel();
        assert_eq!(db.revision().unwrap(), before);
        let mut plan = preview(&old, &db, selection).unwrap();
        assert_eq!(plan.confirm(&mut db), Ok(Outcome::Imported));
        assert_eq!(db.revision().unwrap(), before + 1);
        let mut repeat = preview(&old, &db, selection).unwrap();
        assert_eq!(repeat.confirm(&mut db), Ok(Outcome::AlreadyMatches));
        assert_eq!(db.revision().unwrap(), before + 1);
        assert_eq!(&fs::read(p).unwrap(), data);
    }
    drop(db);
    let db = Database::open_current(&profile).unwrap();
    assert_eq!(
        db.photo_marks(key).unwrap().value(),
        PhotoMarks::new(4, Some(ColorLabel::Green), true).unwrap()
    );
    let markers = db
        .get(
            Collection::TimeMarkers,
            &format!(
                "markers/{}/{}/{}",
                key.profile.0, key.content.0, key.revision.0
            ),
        )
        .unwrap()
        .unwrap();
    // Independent reader, checking the bound digest, both IDs and labels
    // at the same timestamp and their deterministic order after restart.
    let mut expected = vec![1];
    let hash = ring::digest::digest(&ring::digest::SHA256, b"first cut");
    expected.extend(iris_base::text::hex_encode(hash.as_ref()).as_bytes());
    expected.extend(2u16.to_le_bytes());
    for fields in [["a", "第一", ""], ["b", "第二", "gray"]] {
        expected.extend(1234u64.to_le_bytes());
        for text in fields {
            expected.extend((text.len() as u16).to_le_bytes());
            expected.extend(text.as_bytes());
        }
    }
    assert_eq!(markers.value, expected);
    let id = folders::directory_id(db.profile_id(), directory);
    let row = db
        .get(Collection::Progress, &folders::key(&id))
        .unwrap()
        .unwrap();
    assert_eq!(
        folders::decode(&id, &row.value),
        Some(FolderSkip {
            intro_seconds: 24,
            outro_seconds: 51
        })
    );
    let other = folders::directory_id(db.profile_id(), &directory.join("sub"));
    assert!(
        db.get(Collection::Progress, &folders::key(&other))
            .unwrap()
            .is_none()
    );
    assert_eq!(fs::read(path).unwrap(), b"first cut");
}

#[test]
fn metadata_preview_cannot_overwrite_a_changed_target_or_partially_publish() {
    use iris_data::{
        db::{Change, Collection},
        import::media::Selection::*,
    };
    let (_temp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let (_, uri, key) = local(&old, &mut db);
    let file = old.join("annotations.json");
    fs::write(file.with_extension("lock"), []).unwrap();
    let original = original_marks(&uri);
    fs::write(&file, &original).unwrap();
    let mut plan = preview(&old, &db, Annotations).unwrap();
    let rev = db.revision().unwrap();
    fs::write(&file, b"{}").unwrap();
    assert_eq!(plan.confirm(&mut db), Err(ImportError::SourceChanged));
    for invalid in [b"{".as_slice(),br#"{"x":{"rating":6,"rejected":true,"markers":{}}}"#,
        br#"{"x":{"rating":1,"rejected":false,"extra":true,"markers":{}}}"#,
        br#"{"x":{"rating":1,"rejected":false,"markers":{"a":{"label":"x","position_ms":"02","id":"a"}}}}"#,
        br#"{"x":{"rating":1,"rejected":false,"markers":{"a":{"label":"x","position_ms":"0","id":"b"}}}}"#] {
        fs::write(&file,invalid).unwrap();
        assert!(matches!(preview(&old,&db,Annotations),Err(ImportError::InvalidSource)));
    }
    let mut mixed: serde_json::Value = serde_json::from_slice(&original).unwrap();
    mixed["file:///never-granted/no.mp4"] = mixed[&uri].clone();
    fs::write(&file, mixed.to_string()).unwrap();
    let mut plan = preview(&old, &db, Annotations).unwrap();
    assert_eq!(plan.unmatched(), 1);
    assert_eq!(plan.confirm(&mut db), Err(ImportError::Conflict));
    assert_eq!(db.revision().unwrap(), rev);
    fs::write(&file, &original).unwrap();
    let mut stale = preview(&old, &db, Annotations).unwrap();
    let mkey = format!(
        "markers/{}/{}/{}",
        key.profile.0, key.content.0, key.revision.0
    );
    db.commit(
        db.session_id(),
        &[Change {
            collection: Collection::TimeMarkers,
            key: &mkey,
            expected: None,
            value: b"future data",
        }],
    )
    .unwrap();
    assert_eq!(stale.confirm(&mut db), Err(ImportError::TargetChanged));
    assert_eq!(
        preview(&old, &db, Annotations).unwrap().confirm(&mut db),
        Err(ImportError::Conflict)
    );
    assert_eq!(
        db.get(Collection::TimeMarkers, &mkey)
            .unwrap()
            .unwrap()
            .value,
        b"future data"
    );
    assert_eq!(db.photo_marks(key).unwrap().value().rating(), 0);
}

#[test]
fn an_offline_parent_is_reported_once_and_never_grants_path_access() {
    use iris_data::import::media::Selection::FolderSkips;
    let (_tmp, old, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let (path, _, _) = local(&old, &mut db);
    let parent = path.parent().unwrap();
    let rules = serde_json::to_vec(&serde_json::json!({"version":1,"folders":{
        (parent.to_str().unwrap()):{"intro_seconds":8,"outro_seconds":10}
    }}))
    .unwrap();
    fs::write(old.join("folder-skips.lock"), []).unwrap();
    fs::write(old.join("folder-skips.json"), &rules).unwrap();
    let mut library = LibraryIndex::open(&db).unwrap();
    assert_eq!(preview(&old, &db, FolderSkips).unwrap().offline(), 0);
    library
        .disconnect(&mut db, library.revision(), parent)
        .unwrap();
    fs::remove_file(&path).unwrap();
    let mut offline = preview(&old, &db, FolderSkips).unwrap();
    assert_eq!((offline.offline(), offline.items()), (1, 1));
    assert_eq!(offline.confirm(&mut db), Ok(Outcome::Imported));
    assert!(!path.exists());
}
