//! Real SQLite and native originals. No user installation or external medium.
use iris_core::annotations::NoteTarget;
use iris_data::{
    Profile, ProfileMode,
    annotations::Draft,
    backup::{create, preview_repair, preview_restore},
    db::{Database, DbError},
};
use std::{
    collections::BTreeMap,
    fs,
    io::Cursor,
    path::{Path, PathBuf},
};

fn folder(parent: &Path, name: &str) -> PathBuf {
    let child = parent.join(name);
    fs::create_dir(&child).unwrap();
    child
}

fn documents(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    root.read_dir()
        .unwrap()
        .map(|file| {
            let file = file.unwrap();
            (file.file_name().into(), fs::read(file.path()).unwrap())
        })
        .collect()
}

fn save(db: &mut Database<'_>, body: &str) -> iris_data::annotations::Note {
    let mut draft = Draft::new(db, NoteTarget::General).unwrap();
    draft.markdown = body.to_owned();
    draft.save(db).unwrap()
}

fn displace(profile: &Profile, elsewhere: &Path) {
    let root = profile.root().unwrap();
    fs::rename(
        root.join("library.sqlite3"),
        elsewhere.join("prior.sqlite3"),
    )
    .unwrap();
    fs::rename(root.join("works"), elsewhere.join("prior")).unwrap();
}

#[test]
fn joint_snapshot_reopens_conflicts_unsaved_text_original_jpegs_and_prior_versions() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut image = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(8, 8)
        .write_to(&mut image, image::ImageFormat::Jpeg)
        .unwrap();
    let bytes = image.into_inner();
    let digest =
        iris_base::text::hex_encode(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
    let missing = "be".repeat(32);
    let body = format!("原稿\r\n> 字幕与转写\r\n[时间](#t=250)\r\n![帧](attachment:{digest})");
    let mut draft = Draft::new(&db, NoteTarget::General).unwrap();
    draft.markdown = body.clone();
    draft.attach(&db, &digest, &bytes).unwrap();
    let original = draft.save(&mut db).unwrap();
    let mut a = original.edit().unwrap();
    let mut b = original.edit().unwrap();
    a.markdown.push_str("\n左");
    b.markdown.push_str("\n右");
    let left = a.save(&mut db).unwrap();
    let right = b.save(&mut db).unwrap();
    b.markdown
        .push_str(&format!("\n草稿 ![缺失](attachment:{missing})"));
    b.checkpoint(&mut db).unwrap();
    let revision = db.revision().unwrap();
    let root = profile.root().unwrap();
    let secret = b"synthetic only";
    for name in ["feedback-draft.json", "settings.toml", "window-layout.json"] {
        fs::write(root.join(name), secret).unwrap();
    }
    let works = profile.works_dir().unwrap();
    let originals = documents(&works);
    fs::write(works.join("unrecognized.txt"), secret).unwrap();
    let report = create(&db, &archive).unwrap();
    assert_eq!((report.notes, report.drafts, report.detached), (2, 1, 1));
    assert_eq!(report.missing_frames, [(right.id(), missing)]);
    assert_eq!(report.unrecognized, 1);
    assert_eq!(report.revision, revision);
    assert_eq!(archive.read_dir().unwrap().count(), 2);
    assert_eq!(originals, documents(&archive.join("works")));
    assert_eq!(create(&db, &archive), Err(DbError::Conflict));
    assert!(matches!(
        preview_restore(&profile, &archive),
        Err(DbError::Conflict)
    ));
    drop(db);
    displace(&profile, tmp.path());
    let stale = preview_restore(&profile, &archive).unwrap();
    assert!(!root.join("works").exists());
    drop(profile);

    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    assert!(matches!(stale.restore(&profile), Err(DbError::Stale)));
    preview_restore(&profile, &archive).unwrap().cancel();
    assert!(!profile.root().unwrap().join("works").exists());
    let plan = preview_restore(&profile, &archive).unwrap();
    assert_eq!(plan.report().to_copy, originals.len());
    assert_eq!(plan.report().missing_frames, report.missing_frames);
    let db = plan.restore(&profile).unwrap();
    assert_eq!(db.revision(), Ok(revision));
    assert_eq!(documents(&works), originals);
    assert_eq!(db.recoverable_originals().unwrap().len(), 1);
    assert_eq!(db.drafts().unwrap().open[0].markdown, b.markdown);
    assert_eq!(db.note(left.id()).unwrap().markdown(), a.markdown);
    let copy = db.note(right.id()).unwrap();
    assert_eq!(copy.conflict_of(), Some(left.id()));
    assert_eq!(copy.frame(&db, &digest).unwrap(), Some(bytes));
    assert!(
        copy.export(&db, &tmp.path().join("offline.zip"))
            .unwrap()
            .is_empty()
    );
    drop(db);
    let db = Database::open_current(&profile).unwrap();
    assert_eq!(db.search_notes("字幕").unwrap().matches.len(), 2);
    assert_eq!(
        fs::read(profile.root().unwrap().join("settings.toml")).unwrap(),
        secret
    );
}

#[test]
fn repair_only_replenishes_current_identical_rows_and_never_rolls_back_an_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let edited = save(&mut db, "original");
    let kept = save(&mut db, "unchanged");
    create(&db, &archive).unwrap();
    let mut author = edited.edit().unwrap();
    author.markdown = "new local edit".into();
    author.save(&mut db).unwrap();
    let works = profile.works_dir().unwrap();
    let old = documents(&archive.join("works"));
    for name in old.keys() {
        fs::rename(works.join(name), tmp.path().join(name)).unwrap();
    }
    let replaced = preview_repair(&db, &archive).unwrap();
    let live = profile.root().unwrap().join("library.sqlite3");
    let moved = tmp.path().join("same-revision.sqlite3");
    let revision = db.revision().unwrap();
    drop(db);
    fs::rename(&live, &moved).unwrap();
    fs::copy(&moved, &live).unwrap();
    let mut db = Database::open_current(&profile).unwrap();
    assert_eq!(db.revision(), Ok(revision));
    assert_eq!(replaced.repair(&db), Err(DbError::Stale));
    let stale = preview_repair(&db, &archive).unwrap();
    save(&mut db, "unrelated edit");
    assert!(matches!(stale.repair(&db), Err(DbError::Stale)));
    assert_eq!(documents(&works).len(), 2);
    let plan = preview_repair(&db, &archive).unwrap();
    assert_eq!(plan.report().skipped, 1);
    assert_eq!(plan.report().to_copy, 1);
    let file = profile.root().unwrap().join("library.sqlite3");
    let unchanged = fs::read(&file).unwrap();
    plan.repair(&db).unwrap();
    assert_eq!(fs::read(&file).unwrap(), unchanged);
    assert_eq!(db.note(edited.id()).unwrap().markdown(), "new local edit");
    assert_eq!(db.note(kept.id()).unwrap().markdown(), "unchanged");
    assert_eq!(documents(&works).len(), 3);
    assert_eq!(preview_repair(&db, &archive).unwrap().report().to_copy, 0);
    drop(db);
    let reader = Database::open_read_only(&profile).unwrap();
    assert!(matches!(
        preview_repair(&reader, &archive),
        Err(DbError::ReadOnly)
    ));
}

#[test]
fn conflicting_late_file_stops_the_whole_preflight_and_retry_reuses_identical_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "first");
    save(&mut db, "second");
    let root = profile.works_dir().unwrap();
    let expected = documents(&root);
    let (last, bytes) = expected.last_key_value().unwrap();
    fs::write(folder(&archive, "works").join(last), bytes).unwrap();
    let backup = create(&db, &archive).unwrap();
    assert_eq!((backup.already_present, backup.to_copy), (1, 1));
    drop(db);
    displace(&profile, tmp.path());
    let late = preview_restore(&profile, &archive).unwrap();
    let destination = profile.works_dir().unwrap().join(last);
    fs::write(&destination, "edited outside the player").unwrap();
    assert!(matches!(late.restore(&profile), Err(DbError::Stale)));
    assert!(matches!(
        preview_restore(&profile, &archive),
        Err(DbError::Conflict)
    ));
    assert!(!profile.root().unwrap().join("library.sqlite3").exists());
    assert_eq!(documents(&root).len(), 1);
    assert_eq!(
        fs::read_to_string(&destination).unwrap(),
        "edited outside the player"
    );
    fs::rename(&destination, tmp.path().join("keep.md")).unwrap();
    fs::write(&destination, bytes).unwrap();
    let plan = preview_restore(&profile, &archive).unwrap();
    assert_eq!(
        (plan.report().already_present, plan.report().to_copy),
        (1, 1)
    );
    let restored = plan.restore(&profile).unwrap();
    assert_eq!(restored.search_notes("").unwrap().matches.len(), 2);
    assert_eq!(documents(&root), expected);
}

#[test]
fn replaced_backup_database_or_original_and_late_journal_stop_before_any_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "protected");
    create(&db, &archive).unwrap();
    drop(db);
    displace(&profile, tmp.path());
    let works = archive.join("works");
    let body = works.read_dir().unwrap().next().unwrap().unwrap().path();
    let sqlite = archive.join("library.sqlite3");
    for path in [&body, &sqlite] {
        let plan = preview_restore(&profile, &archive).unwrap();
        let detached = tmp.path().join(path.file_name().unwrap());
        fs::rename(path, &detached).unwrap();
        fs::copy(&detached, path).unwrap();
        assert!(matches!(plan.restore(&profile), Err(DbError::Stale)));
        assert!(!profile.root().unwrap().join("works").exists());
    }
    let plan = preview_restore(&profile, &archive).unwrap();
    let journal = archive.join("library.sqlite3-journal");
    fs::write(&journal, "unfinished").unwrap();
    assert!(matches!(plan.restore(&profile), Err(DbError::ReadOnly)));
    assert_eq!(fs::read_to_string(&journal).unwrap(), "unfinished");
    assert!(!profile.root().unwrap().join("works").exists());
    fs::rename(journal, tmp.path().join("journal")).unwrap();
    fs::write(body, "truncated").unwrap();
    assert!(matches!(
        preview_restore(&profile, &archive),
        Err(DbError::Corrupt)
    ));
    assert!(!profile.root().unwrap().join("library.sqlite3").exists());
}

#[test]
fn foreign_or_future_schema_never_supplies_files_to_a_new_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "fixture");
    create(&db, &archive).unwrap();
    drop(db);
    displace(&profile, tmp.path());
    let other = Profile::open(&folder(tmp.path(), "other"), ProfileMode::Normal).unwrap();
    assert!(matches!(
        preview_restore(&other, &archive),
        Err(DbError::Stale)
    ));
    assert!(!other.root().unwrap().join("works").exists());
    let sqlite = archive.join("library.sqlite3");
    rusqlite::Connection::open(&sqlite)
        .unwrap()
        .execute_batch("ALTER TABLE records ADD COLUMN future INTEGER")
        .unwrap();
    let before = fs::read(&sqlite).unwrap();
    assert!(matches!(
        preview_restore(&profile, &archive),
        Err(DbError::Unsupported)
    ));
    assert_eq!(fs::read(sqlite).unwrap(), before);
    assert!(!profile.root().unwrap().join("works").exists());
}

#[cfg(unix)]
#[test]
fn linked_or_replaced_work_directories_never_supply_an_original() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "fixture");
    let original = profile
        .works_dir()
        .unwrap()
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let alias = tmp.path().join("alias");
    fs::hard_link(&original, &alias).unwrap();
    assert!(create(&db, &archive).is_err());
    assert!(!archive.join("library.sqlite3").exists());
    fs::remove_file(alias).unwrap();
    create(&db, &archive).unwrap();
    drop(db);
    displace(&profile, tmp.path());
    let plan = preview_restore(&profile, &archive).unwrap();
    let redirected = folder(tmp.path(), "redirected");
    symlink(&redirected, profile.root().unwrap().join("works")).unwrap();
    assert!(plan.restore(&profile).is_err());
    assert_eq!(redirected.read_dir().unwrap().count(), 0);
}

#[test]
fn replacing_an_empty_repair_directory_invalidates_the_review() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "still indexed");
    create(&db, &archive).unwrap();
    let works = profile.works_dir().unwrap();
    fs::rename(&works, tmp.path().join("saved")).unwrap();
    profile.works_dir().unwrap();
    let plan = preview_repair(&db, &archive).unwrap();
    fs::rename(&works, tmp.path().join("empty")).unwrap();
    profile.works_dir().unwrap();
    assert_eq!(plan.repair(&db), Err(DbError::Stale));
    assert!(documents(&works).is_empty());
}

#[cfg(unix)]
fn setup() -> (tempfile::TempDir, PathBuf, Profile) {
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    (tmp, archive, profile)
}

#[cfg(unix)]
#[test]
fn create_and_preview_fail_closed_when_works_is_a_symlink() {
    use std::os::unix::fs::symlink;
    let (tmp, archive, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "protected");
    let decoy = folder(tmp.path(), "decoy");
    symlink(&decoy, archive.join("works")).unwrap();
    assert!(create(&db, &archive).is_err());
    assert!(decoy.read_dir().unwrap().next().is_none());

    let real = folder(tmp.path(), "real");
    create(&db, &real).unwrap();
    drop(db);
    displace(&profile, tmp.path());
    fs::rename(real.join("works"), tmp.path().join("moved-works")).unwrap();
    symlink(tmp.path().join("moved-works"), real.join("works")).unwrap();
    assert!(preview_restore(&profile, &real).is_err());
}

#[test]
fn selective_backup_exports_previews_and_restores_chosen_sections_fail_closed() {
    use iris_data::{
        backup::{BackupSections, export_selective, preview_selective_sections, restore_selective},
        config::{Change, Config, DeviceFile, SavedKeymap, SavedPresets},
    };
    let tmp = tempfile::tempdir().unwrap();
    let dest_dir = folder(tmp.path(), "exports");
    let archive = dest_dir.join("iris-profile-backup.json");
    let src = Profile::open(&folder(tmp.path(), "src"), ProfileMode::Normal).unwrap();
    let mut src_db = Database::open(&src).unwrap();
    let mut cfg = Config::open(&src).unwrap();
    cfg.commit(cfg.revision(), &[Change::SecondarySubPos(95)])
        .unwrap();
    let km = SavedKeymap {
        scheme: "iina".into(),
        payload: r#"{"overrides":{"toggle_pause":"p"}}"#.into(),
    };
    let mut km_file = DeviceFile::keymap(&src).unwrap();
    let _ = km_file.read::<SavedKeymap>().unwrap();
    km_file.commit(&km).unwrap();
    let presets = SavedPresets {
        payload: r#"{"presets":[{"id":"focus"}]}"#.into(),
    };
    let mut pf = DeviceFile::presets(&src).unwrap();
    let _ = pf.read::<SavedPresets>().unwrap();
    pf.commit(&presets).unwrap();
    for u in ["file:///film/a.mkv", "file:///film/b.mkv"] {
        src_db.set_favorite(src.session_id(), u, true).unwrap();
    }
    let none = BackupSections {
        settings: false,
        shortcuts: false,
        presets: false,
        bookmarks: false,
    };
    assert_eq!(
        export_selective(&src_db, &archive, none),
        Err(DbError::Invalid)
    );
    let exported = export_selective(&src_db, &archive, BackupSections::default()).unwrap();
    assert!(exported.settings && exported.shortcuts && exported.bytes > 0);
    assert_eq!((exported.presets, exported.bookmarks), (1, 2));
    assert!(export_selective(&src_db, &archive, BackupSections::default()).is_err());
    assert_eq!(
        preview_selective_sections(&archive).unwrap(),
        BackupSections::default()
    );

    let dst = Profile::open(&folder(tmp.path(), "dst"), ProfileMode::Normal).unwrap();
    let mut dst_db = Database::open(&dst).unwrap();
    let subset = BackupSections {
        shortcuts: true,
        bookmarks: true,
        ..none
    };
    let restored = restore_selective(&mut dst_db, &archive, subset).unwrap();
    assert!(!restored.settings && restored.shortcuts);
    assert_eq!((restored.presets, restored.bookmarks), (0, 2));
    assert_eq!(
        Config::open(&dst).unwrap().preferences().secondary_sub_pos,
        0
    );
    assert_eq!(
        DeviceFile::keymap(&dst)
            .unwrap()
            .read::<SavedKeymap>()
            .unwrap(),
        Some(km)
    );
    assert_eq!(
        dst_db.list_favorites().unwrap(),
        vec!["file:///film/a.mkv", "file:///film/b.mkv"]
    );
    assert_eq!(
        DeviceFile::presets(&dst)
            .unwrap()
            .read::<SavedPresets>()
            .unwrap(),
        None
    );

    drop(dst_db);
    let mut ro = Database::open_read_only(&dst).unwrap();
    assert_eq!(
        restore_selective(&mut ro, &archive, BackupSections::default()),
        Err(DbError::ReadOnly)
    );
    drop(ro);

    let tampered = dest_dir.join("tampered.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&archive).unwrap()).unwrap();
    json["payload"]["settings"]["secondary_sub_pos"] = 42.into();
    fs::write(&tampered, serde_json::to_vec(&json).unwrap()).unwrap();
    let mut dst_db = Database::open_current(&dst).unwrap();
    assert_eq!(
        restore_selective(&mut dst_db, &tampered, BackupSections::default()),
        Err(DbError::Corrupt)
    );
    assert_eq!(
        Config::open(&dst).unwrap().preferences().secondary_sub_pos,
        0
    );
}

#[test]
fn selective_restore_batches_bookmarks_atomically_and_skips_existing() {
    use iris_data::backup::{BackupSections, export_selective, restore_selective};
    let tmp = tempfile::tempdir().unwrap();
    let (src_dir, dst_dir, out_dir) = (
        folder(tmp.path(), "s"),
        folder(tmp.path(), "d"),
        folder(tmp.path(), "o"),
    );
    let src = Profile::open(&src_dir, ProfileMode::Normal).unwrap();
    let mut src_db = Database::open(&src).unwrap();
    let s = src_db.session_id();
    for i in 0..25 {
        src_db
            .set_favorite(s, &format!("file:///library/item_{i:02}.mkv"), true)
            .unwrap();
    }
    let archive = out_dir.canonicalize().unwrap().join("favs.json");
    let only_bookmarks = BackupSections {
        settings: false,
        shortcuts: false,
        presets: false,
        bookmarks: true,
    };
    export_selective(&src_db, &archive, only_bookmarks).unwrap();

    let dst = Profile::open(&dst_dir, ProfileMode::Normal).unwrap();
    let mut dst_db = Database::open(&dst).unwrap();
    let ds = dst_db.session_id();
    for i in 0..5 {
        dst_db
            .set_favorite(ds, &format!("file:///library/item_{i:02}.mkv"), true)
            .unwrap();
    }
    let rev_before = dst_db.revision().unwrap();
    assert_eq!(
        restore_selective(&mut dst_db, &archive, only_bookmarks)
            .unwrap()
            .bookmarks,
        20
    );
    assert_eq!(
        (
            dst_db.revision().unwrap(),
            dst_db.list_favorites().unwrap().len()
        ),
        (rev_before + 1, 25)
    );
    assert_eq!(
        restore_selective(&mut dst_db, &archive, only_bookmarks)
            .unwrap()
            .bookmarks,
        0
    );
    assert_eq!(dst_db.revision().unwrap(), rev_before + 1);
}
