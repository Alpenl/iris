//! Real SQLite and native originals. No user installation or external medium.
use iris_core::annotations::NoteTarget;
use iris_data::{
    Profile, ProfileMode,
    annotations::Draft,
    backup::{
        BackupSections, Report, SelectionChecks, SelectiveBackupReport, SelectiveRestore,
        export_selective, preview_create, preview_repair, preview_restore,
    },
    config::Config,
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

fn create(db: &Database<'_>, folder: &Path) -> Result<Report, DbError> {
    preview_create(db, folder)?.create(db)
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

fn setup() -> (tempfile::TempDir, PathBuf, Profile) {
    let tmp = tempfile::tempdir().unwrap();
    let archive = folder(tmp.path(), "snapshot");
    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    (tmp, archive, profile)
}

#[test]
fn creation_pins_a_database_and_every_source_file_without_publishing_during_review() {
    let (tmp, archive, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "original");
    let works = profile.works_dir().unwrap();
    let ignored = works.join("unrelated.dat");
    fs::write(&ignored, "other").unwrap();
    let original = documents(&works);
    let database = profile.root().unwrap().join("library.sqlite3");
    let expected = fs::metadata(&database).unwrap().len() + 13;
    let plan = preview_create(&db, &archive).unwrap();
    assert_eq!(plan.source_bytes(), expected);
    assert_eq!(plan.source_files(), 2);
    assert_eq!(plan.report().unrecognized, 1);
    assert_eq!(plan.report().write_bytes, expected - 5);
    plan.cancel();
    assert!(documents(&archive).is_empty());
    assert_eq!(documents(&works), original);

    let plan = preview_create(&db, &archive).unwrap();
    let saved = tmp.path().join("saved.dat");
    fs::rename(&ignored, &saved).unwrap();
    fs::copy(&saved, &ignored).unwrap();
    assert_eq!(plan.create(&db), Err(DbError::Stale));
    assert!(documents(&archive).is_empty());

    let plan = preview_create(&db, &archive).unwrap();
    drop(db);
    let held = tmp.path().join("same-revision.sqlite3");
    fs::rename(&database, &held).unwrap();
    fs::copy(&held, &database).unwrap();
    let mut db = Database::open_current(&profile).unwrap();
    assert_eq!(db.revision(), Ok(plan.report().revision));
    assert_eq!(plan.create(&db), Err(DbError::Stale));
    assert!(documents(&archive).is_empty());
    let plan = preview_create(&db, &archive).unwrap();
    save(&mut db, "other window");
    assert_eq!(plan.create(&db), Err(DbError::Stale));
    assert!(documents(&archive).is_empty());
    let backup = create(&db, &archive).unwrap();
    assert_eq!((backup.notes, backup.to_copy), (2, 2));
    assert!(!archive.join("works/unrelated.dat").exists());
    assert_eq!(fs::read_to_string(ignored).unwrap(), "other");
}

#[test]
fn replacing_the_backup_root_does_not_preserve_consent_even_if_its_files_are_moved_back() {
    use iris_base::fs_util::{file_object_id, open_directory};

    let (tmp, archive, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "recoverable");
    let empty = folder(&archive, "works");
    let reviewed = preview_create(&db, &archive).unwrap();
    fs::rename(&empty, tmp.path().join("empty")).unwrap();
    fs::create_dir(&empty).unwrap();
    assert_eq!(reviewed.create(&db), Err(DbError::Stale));
    assert!(documents(&empty).is_empty());
    create(&db, &archive).unwrap();
    fs::rename(profile.works_dir().unwrap(), tmp.path().join("originals")).unwrap();
    let repair = preview_repair(&db, &archive).unwrap();
    let before_read = preview_repair(&db, &archive).unwrap();
    let directory_id = |path: &Path| file_object_id(&open_directory(path).unwrap()).unwrap();
    let children = || {
        (
            directory_id(&archive.join("works")),
            file_object_id(&fs::File::open(archive.join("library.sqlite3")).unwrap()).unwrap(),
        )
    };
    let (root, originals) = (directory_id(&archive), children());

    // Windows can rename the pinned works directory itself, but rejects
    // moving its parent while that child is open. Keep both reviews alive.
    let moved = folder(tmp.path(), "held");
    let entries = ["library.sqlite3", "works"];
    for name in entries {
        fs::rename(archive.join(name), moved.join(name)).unwrap();
    }
    fs::rename(&archive, tmp.path().join("old-root")).unwrap();
    fs::create_dir(&archive).unwrap();
    assert_ne!(directory_id(&archive), root);

    // Touching the replacement's database path would report Invalid.
    // Reject the directory itself before inspecting any of its children.
    let decoy = folder(&archive, "library.sqlite3");
    assert_eq!(before_read.repair(&db), Err(DbError::Stale));
    fs::rename(decoy, tmp.path().join("decoy")).unwrap();
    for name in entries {
        fs::rename(moved.join(name), archive.join(name)).unwrap();
    }
    assert_eq!(children(), originals);
    assert_eq!(repair.repair(&db), Err(DbError::Stale));
    assert!(!profile.root().unwrap().join("works").exists());
    let repair = preview_repair(&db, &archive).unwrap();
    assert_eq!(repair.repair(&db).unwrap().to_copy, 1);
}

#[test]
fn joint_snapshot_reopens_conflicts_unsaved_text_original_jpegs_and_prior_versions() {
    let (tmp, archive, profile) = setup();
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
    assert_eq!(
        preview_restore(&profile, &archive).err(),
        Some(DbError::Conflict)
    );
    drop(db);
    displace(&profile, tmp.path());
    let stale = preview_restore(&profile, &archive).unwrap();
    assert!(!root.join("works").exists());
    drop(profile);

    let profile = Profile::open(tmp.path(), ProfileMode::Normal).unwrap();
    assert_eq!(stale.restore(&profile).err(), Some(DbError::Stale));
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
    let zip = tmp.path().join("offline.zip");
    assert!(copy.export(&db, &zip).unwrap().is_empty());
    drop(db);
    let db = Database::open_current(&profile).unwrap();
    assert_eq!(db.search_notes("字幕").unwrap().matches.len(), 2);
    let cfg = profile.root().unwrap().join("settings.toml");
    assert_eq!(fs::read(cfg).unwrap(), secret);
}

#[test]
fn repair_only_replenishes_current_identical_rows_and_never_rolls_back_an_edit() {
    let (tmp, archive, profile) = setup();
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
    let (tmp, archive, profile) = setup();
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
    assert_eq!(late.restore(&profile).err(), Some(DbError::Stale));
    assert_eq!(
        preview_restore(&profile, &archive).err(),
        Some(DbError::Conflict)
    );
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
    let (tmp, archive, profile) = setup();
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
        assert_eq!(plan.restore(&profile).err(), Some(DbError::Stale));
        assert!(!profile.root().unwrap().join("works").exists());
    }
    let plan = preview_restore(&profile, &archive).unwrap();
    let journal = archive.join("library.sqlite3-journal");
    fs::write(&journal, "unfinished").unwrap();
    assert_eq!(plan.restore(&profile).err(), Some(DbError::ReadOnly));
    assert_eq!(fs::read_to_string(&journal).unwrap(), "unfinished");
    assert!(!profile.root().unwrap().join("works").exists());
    fs::rename(journal, tmp.path().join("journal")).unwrap();
    fs::write(body, "truncated").unwrap();
    assert_eq!(
        preview_restore(&profile, &archive).err(),
        Some(DbError::Corrupt)
    );
    assert!(!profile.root().unwrap().join("library.sqlite3").exists());
}

#[test]
fn foreign_or_future_schema_never_supplies_files_to_a_new_profile() {
    let (tmp, archive, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    save(&mut db, "fixture");
    create(&db, &archive).unwrap();
    drop(db);
    displace(&profile, tmp.path());
    let other = Profile::open(&folder(tmp.path(), "other"), ProfileMode::Normal).unwrap();
    assert_eq!(
        preview_restore(&other, &archive).err(),
        Some(DbError::Stale)
    );
    assert!(!other.root().unwrap().join("works").exists());
    let sqlite = archive.join("library.sqlite3");
    let sql = "ALTER TABLE records ADD COLUMN future INTEGER";
    rusqlite::Connection::open(&sqlite)
        .unwrap()
        .execute_batch(sql)
        .unwrap();
    let before = fs::read(&sqlite).unwrap();
    assert_eq!(
        preview_restore(&profile, &archive).err(),
        Some(DbError::Unsupported)
    );
    assert_eq!(fs::read(sqlite).unwrap(), before);
    assert!(!profile.root().unwrap().join("works").exists());
}

#[cfg(unix)]
#[test]
fn linked_or_replaced_work_directories_never_supply_an_original() {
    use std::os::unix::fs::symlink;
    let (tmp, archive, profile) = setup();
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
fn retired_damaged_note_unblocks_full_backup_and_restore_with_or_without_corrupt_file_on_disk() {
    use iris_data::db::Collection;

    let (tmp, archive, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let n1 = save(&mut db, "first note body");
    let n2 = save(&mut db, "second healthy note");
    let mut edit = n1.edit().unwrap();
    edit.markdown = "recovered text".into();

    // Corrupt N1's original .md file on disk.
    let works = profile.works_dir().unwrap();
    let n1_file = works
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| fs::read_to_string(p).is_ok_and(|s| s == "first note body"))
        .unwrap();
    let n1_key = n1_file
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .split_once('-')
        .unwrap()
        .0
        .to_owned();
    fs::write(&n1_file, "tampered bytes").unwrap();
    let n3 = edit.save_as_copy(&mut db).unwrap();

    // 1. Before retiring Collection::Notes[N1], backup fails closed with DbError::Corrupt.
    assert_eq!(preview_create(&db, &archive).err(), Some(DbError::Corrupt));

    // 2. Retire the damaged index row (leaving the tampered disk file untouched).
    assert_eq!(
        db.delete_prefix(db.session_id(), Collection::Notes, &n1_key)
            .unwrap(),
        1
    );

    // 3. Keeping the tampered file on disk: backup succeeds, pins tampered file without copying it,
    //    reports damaged_originals == 1, and produces a 100% restorable backup!
    let plan = preview_create(&db, &archive).unwrap();
    assert_eq!(plan.report().notes, 2);
    assert_eq!(plan.report().damaged_originals, 1);
    assert_eq!(plan.report().to_copy, 2);

    // Modifying the pinned tampered file mid-backup invalidates the review (fail-closed Stale).
    fs::write(&n1_file, "tampered again!!").unwrap();
    assert_eq!(plan.create(&db), Err(DbError::Stale));
    assert!(documents(&archive).is_empty());

    // Re-preview and complete backup with tampered file still untouched on disk.
    let report = create(&db, &archive).unwrap();
    assert_eq!(
        (report.notes, report.damaged_originals, report.to_copy),
        (2, 1, 2)
    );
    assert_eq!(fs::read_to_string(&n1_file).unwrap(), "tampered again!!");
    assert!(
        !archive
            .join("works")
            .join(n1_file.file_name().unwrap())
            .exists()
    );

    // Restore from the backup succeeds cleanly with both healthy notes N2 and N3.
    drop(db);
    displace(&profile, tmp.path());
    let restored = preview_restore(&profile, &archive)
        .unwrap()
        .restore(&profile)
        .unwrap();
    assert_eq!(
        restored.note(n2.id()).unwrap().markdown(),
        "second healthy note"
    );
    assert_eq!(restored.note(n3.id()).unwrap().markdown(), "recovered text");
    drop(restored);

    // 4. Also succeeds cleanly when the tampered file is removed from disk.
    let archive2 = folder(tmp.path(), "snapshot2");
    let db2 = Database::open_current(&profile).unwrap();
    let report2 = create(&db2, &archive2).unwrap();
    assert_eq!(
        (report2.notes, report2.damaged_originals, report2.to_copy),
        (2, 0, 2)
    );

    // 5. Restore/repair MUST stay strict: any corrupted detached original inside
    //    a backup archive fails closed with DbError::Corrupt.
    let bogus = format!("{}-{}.md", "de".repeat(16), "ad".repeat(32));
    fs::write(archive2.join("works").join(&bogus), "corrupted detached").unwrap();
    assert_eq!(
        preview_repair(&db2, &archive2).err(),
        Some(DbError::Corrupt)
    );
    drop(db2);
    displace(&profile, &folder(tmp.path(), "displaced2"));
    assert_eq!(
        preview_restore(&profile, &archive2).err(),
        Some(DbError::Corrupt)
    );
}

#[test]
fn two_stage_backup_runs_off_writer_and_honors_cancel_token() {
    use iris_base::rt::CancelToken;
    use iris_data::backup::snapshot_create;

    let (tmp, archive, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let n1 = save(&mut db, "first body");
    let n2 = save(&mut db, "second body");

    // Cancelled during off-writer prepare returns Stale without creating destination files.
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let snap = snapshot_create(&db, &archive).unwrap();
    assert_eq!(snap.prepare(&cancelled).err(), Some(DbError::Stale));
    assert!(documents(&archive).is_empty());

    // Cancelled during off-writer stage_files returns Stale without publishing DB.
    let live = CancelToken::new();
    let mut plan = snapshot_create(&db, &archive)
        .unwrap()
        .prepare(&live)
        .unwrap();
    plan.verify_live(&db).unwrap();
    live.cancel();
    assert_eq!(plan.stage_files(&live), Err(DbError::Stale));
    assert!(!archive.join("library.sqlite3").exists());

    // Normal control: off-writer prepare + stage_files + brief publish_database succeeds.
    let archive2 = folder(tmp.path(), "snapshot-ok");
    let live = CancelToken::new();
    let mut plan = snapshot_create(&db, &archive2)
        .unwrap()
        .prepare(&live)
        .unwrap();
    plan.verify_live(&db).unwrap();
    plan.stage_files(&live).unwrap();
    let report = plan.publish_database(&db).unwrap();
    assert_eq!((report.notes, report.to_copy), (2, 2));
    drop(db);
    displace(&profile, tmp.path());
    let restored = preview_restore(&profile, &archive2)
        .unwrap()
        .restore(&profile)
        .unwrap();
    assert_eq!(restored.note(n1.id()).unwrap().markdown(), "first body");
    assert_eq!(restored.note(n2.id()).unwrap().markdown(), "second body");
}

#[test]
fn replacing_an_empty_repair_directory_invalidates_the_review() {
    let (tmp, archive, profile) = setup();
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

// The desktop uses its own full keymap and personal layout parsers.
const PRESET: &str = r#"{"id":"focus"}"#;
const CHECKS: SelectionChecks = SelectionChecks {
    shortcuts: |s| {
        matches!(s.scheme.as_str(), "mpv" | "iina")
            && serde_json::from_str::<serde_json::Value>(&s.payload).is_ok()
    },
    preset: |s| s == PRESET,
};

fn restore_selective(
    db: &mut Database<'_>,
    source: &Path,
    sections: BackupSections,
) -> Result<SelectiveBackupReport, DbError> {
    let plan = SelectiveRestore::review(db, source, sections, CHECKS)?;
    let mut cfg = Config::open(db.profile())?;
    plan.confirm(db, Some(&mut cfg))
}

#[test]
fn selective_backup_exports_previews_and_restores_chosen_sections_fail_closed() {
    use iris_data::config::{Change, DeviceFile, SavedKeymap};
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
    let preset = Some(PRESET.to_owned());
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
        export_selective(&src_db, &archive, none, preset.clone(), CHECKS),
        Err(DbError::Invalid)
    );
    let all = BackupSections::default();
    let exported = export_selective(&src_db, &archive, all, preset.clone(), CHECKS).unwrap();
    assert!(exported.settings && exported.shortcuts && exported.bytes > 0);
    assert_eq!((exported.presets, exported.bookmarks), (1, 2));
    assert!(export_selective(&src_db, &archive, all, preset.clone(), CHECKS).is_err());

    let dst = Profile::open(&folder(tmp.path(), "dst"), ProfileMode::Normal).unwrap();
    let mut dst_db = Database::open(&dst).unwrap();
    let pick = BackupSections {
        shortcuts: true,
        bookmarks: true,
        ..none
    };
    let full = SelectiveRestore::review(&dst_db, &archive, all, CHECKS).unwrap();
    assert_eq!(full.report(), exported);
    assert_eq!(full.preset(), Some(PRESET));
    drop(full);
    assert!(dst_db.list_favorites().unwrap().is_empty());
    assert!(!dst.root().unwrap().join("keymap.json").exists());
    let plan = SelectiveRestore::review(&dst_db, &archive, pick, CHECKS).unwrap();
    assert_eq!(plan.preset(), None);
    let restored = plan.confirm(&mut dst_db, None).unwrap();
    assert!(!restored.settings && restored.shortcuts);
    assert_eq!((restored.presets, restored.bookmarks), (0, 2));
    assert_eq!(
        Config::open(&dst).unwrap().preferences().secondary_sub_pos,
        0
    );
    let got_km = DeviceFile::keymap(&dst)
        .unwrap()
        .read::<SavedKeymap>()
        .unwrap();
    assert_eq!(got_km, Some(km));
    assert_eq!(
        dst_db.list_favorites().unwrap(),
        ["file:///film/a.mkv", "file:///film/b.mkv"]
    );
    drop(dst_db);
    let mut ro = Database::open_read_only(&dst).unwrap();
    assert_eq!(
        restore_selective(&mut ro, &archive, all),
        Err(DbError::ReadOnly)
    );
    drop(ro);

    let tampered = dest_dir.join("tampered.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&archive).unwrap()).unwrap();
    json["payload"]["settings"]["secondary_sub_pos"] = 42.into();
    fs::write(&tampered, serde_json::to_vec(&json).unwrap()).unwrap();
    let mut dst_db = Database::open_current(&dst).unwrap();
    assert_eq!(
        restore_selective(&mut dst_db, &tampered, all),
        Err(DbError::Corrupt)
    );
    assert_eq!(
        Config::open(&dst).unwrap().preferences().secondary_sub_pos,
        0
    );
}

#[test]
fn selective_restore_batches_bookmarks_atomically_and_skips_existing() {
    let tmp = tempfile::tempdir().unwrap();
    let src = Profile::open(&folder(tmp.path(), "s"), ProfileMode::Normal).unwrap();
    let mut src_db = Database::open(&src).unwrap();
    let s = src_db.session_id();
    for i in 0..25 {
        src_db
            .set_favorite(s, &format!("file:///library/item_{i:02}.mkv"), true)
            .unwrap();
    }
    let archive = folder(tmp.path(), "o")
        .canonicalize()
        .unwrap()
        .join("favs.json");
    let only_bm = BackupSections {
        settings: false,
        shortcuts: false,
        presets: false,
        bookmarks: true,
    };
    export_selective(&src_db, &archive, only_bm, None, CHECKS).unwrap();

    let dst = Profile::open(&folder(tmp.path(), "d"), ProfileMode::Normal).unwrap();
    let mut dst_db = Database::open(&dst).unwrap();
    let ds = dst_db.session_id();
    for i in 0..5 {
        dst_db
            .set_favorite(ds, &format!("file:///library/item_{i:02}.mkv"), true)
            .unwrap();
    }
    let rev_before = dst_db.revision().unwrap();
    assert_eq!(
        restore_selective(&mut dst_db, &archive, only_bm)
            .unwrap()
            .bookmarks,
        20
    );
    assert_eq!(dst_db.revision().unwrap(), rev_before + 1);
    assert_eq!(dst_db.list_favorites().unwrap().len(), 25);
    assert_eq!(
        restore_selective(&mut dst_db, &archive, only_bm)
            .unwrap()
            .bookmarks,
        0
    );
    assert_eq!(dst_db.revision().unwrap(), rev_before + 1);
}

#[test]
fn selective_restore_fails_closed_before_writing_when_target_device_file_is_damaged() {
    use iris_data::config::{Change, DeviceFile, SavedKeymap};
    let tmp = tempfile::tempdir().unwrap();
    let src = Profile::open(&folder(tmp.path(), "src_fc"), ProfileMode::Normal).unwrap();
    let mut cfg = Config::open(&src).unwrap();
    cfg.commit(cfg.revision(), &[Change::SeekStep(12.0)])
        .unwrap();
    let mut km = DeviceFile::keymap(&src).unwrap();
    let _ = km.read::<SavedKeymap>().unwrap();
    km.commit(&SavedKeymap {
        scheme: "mpv".into(),
        payload: "{}".into(),
    })
    .unwrap();
    let preset = Some(PRESET.to_owned());
    let mut src_db = Database::open(&src).unwrap();
    src_db
        .set_favorite(src_db.session_id(), "file:///ok.mkv", true)
        .unwrap();
    let archive = folder(tmp.path(), "out_fc")
        .canonicalize()
        .unwrap()
        .join("bundle.json");
    let all = BackupSections::default();
    export_selective(&src_db, &archive, all, preset.clone(), CHECKS).unwrap();

    let dst = Profile::open(&folder(tmp.path(), "dst_fc"), ProfileMode::Normal).unwrap();
    let root = dst.root().unwrap().to_owned();
    fs::write(root.join("keymap.json"), b"{corrupt").unwrap();
    let mut dst_db = Database::open(&dst).unwrap();
    let rev0 = dst_db.revision().unwrap();
    assert_eq!(
        restore_selective(&mut dst_db, &archive, all),
        Err(DbError::Corrupt)
    );
    assert!(!root.join("settings.toml").exists());
    assert_eq!(fs::read(root.join("keymap.json")).unwrap(), b"{corrupt");
    assert_eq!(dst_db.revision().unwrap(), rev0);
    assert!(dst_db.list_favorites().unwrap().is_empty());
}

#[test]
fn selective_review_pins_source_and_targets_and_applies_only_portable_changes_once() {
    use iris_data::config::{Change, DeviceFile, SavedKeymap};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let src = Profile::open(&folder(dir, "portable-source"), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&src).unwrap();
    let mut cfg = Config::open(&src).unwrap();
    let private_path = folder(dir, "source-secret-screenshots");
    cfg.commit(
        cfg.revision(),
        &[
            Change::SeekStep(19.),
            Change::ScreenshotDir(private_path.display().to_string()),
        ],
    )
    .unwrap();
    db.set_favorite(db.session_id(), "file:///two.mkv", true)
        .unwrap();
    let mut keys = DeviceFile::keymap(&src).unwrap();
    keys.read::<SavedKeymap>().unwrap();
    let map = SavedKeymap {
        scheme: "mpv".into(),
        payload: "{}".into(),
    };
    keys.commit(&map).unwrap();
    let sections = BackupSections::default();
    let backup = folder(dir, "output").join("backup.json");
    export_selective(&db, &backup, sections, Some(PRESET.into()), CHECKS).unwrap();
    assert!(
        !fs::read_to_string(&backup)
            .unwrap()
            .contains("source-secret-screenshots")
    );

    let dst = Profile::open(&folder(dir, "portable-target"), ProfileMode::Normal).unwrap();
    let settings = dst.root().unwrap().join("settings.toml");
    fs::write(&settings, "# Keep\nfuture = 3\n").unwrap();
    let mut live = Config::open(&dst).unwrap();
    let target_path = folder(dir, "target-screenshots").display().to_string();
    live.commit(
        live.revision(),
        &[Change::ScreenshotDir(target_path.clone())],
    )
    .unwrap();
    let mut dst_db = Database::open(&dst).unwrap();
    let review =
        |db: &Database<'_>| SelectiveRestore::review(db, &backup, sections, CHECKS).unwrap();
    let verify = |plan: SelectiveRestore, db: &mut Database<'_>, cfg: &mut Config<'_>| {
        assert_eq!(plan.confirm(db, Some(cfg)), Err(DbError::Stale));
        assert_eq!(cfg.preferences().seek_step, 5.);
        assert!(!db.is_favorite("file:///two.mkv").unwrap());
    };
    let pending = review(&dst_db);
    let original = fs::read(&backup).unwrap();
    fs::rename(&backup, backup.with_extension("original")).unwrap();
    fs::write(&backup, &original).unwrap();
    verify(pending, &mut dst_db, &mut live);
    let pending = review(&dst_db);
    live.commit(live.revision(), &[Change::Language("en".into())])
        .unwrap();
    verify(pending, &mut dst_db, &mut live);
    let pending = review(&dst_db);
    dst_db
        .set_favorite(dst_db.session_id(), "file:///one.mkv", true)
        .unwrap();
    verify(pending, &mut dst_db, &mut live);
    let pending = review(&dst_db);
    let mut target_keys = DeviceFile::keymap(&dst).unwrap();
    assert_eq!(target_keys.read::<SavedKeymap>().unwrap(), None);
    target_keys
        .commit(&SavedKeymap {
            scheme: "iina".into(),
            ..map.clone()
        })
        .unwrap();
    verify(pending, &mut dst_db, &mut live);
    assert_eq!(
        target_keys.read::<SavedKeymap>().unwrap().unwrap().scheme,
        "iina"
    );
    let pending = review(&dst_db);
    assert_eq!(pending.preset(), Some(PRESET));
    assert_eq!(pending.report().bookmarks, 1);
    pending.confirm(&mut dst_db, Some(&mut live)).unwrap();
    assert_eq!(live.preferences().screenshot_dir, target_path);
    assert_eq!(live.preferences().seek_step, 19.);
    assert_eq!(
        DeviceFile::keymap(&dst)
            .unwrap()
            .read::<SavedKeymap>()
            .unwrap(),
        Some(map)
    );
    assert!(
        fs::read_to_string(&settings)
            .unwrap()
            .contains("# Keep\nfuture = 3")
    );
    let revision = (live.revision(), dst_db.revision().unwrap());
    let saved = DeviceFile::keymap(&dst).unwrap();
    let retry = review(&dst_db);
    assert_eq!(retry.report().bookmarks, 0);
    retry.confirm(&mut dst_db, Some(&mut live)).unwrap();
    assert_eq!((live.revision(), dst_db.revision().unwrap()), revision);
    let mut saved = saved;
    assert!(saved.read::<SavedKeymap>().is_ok());
    live.commit(live.revision(), &[Change::SeekStep(17.)])
        .unwrap();
    assert_eq!(Config::open(&dst).unwrap().preferences().seek_step, 17.);
}

#[test]
fn selective_restore_validates_selected_payloads_before_any_write() {
    use iris_data::config::{Change, DeviceFile, SavedKeymap};
    let tmp = tempfile::tempdir().unwrap();
    let src = Profile::open(&folder(tmp.path(), "source"), ProfileMode::Normal).unwrap();
    let mut source = Database::open(&src).unwrap();
    let mut cfg = Config::open(&src).unwrap();
    cfg.commit(cfg.revision(), &[Change::SeekStep(12.)])
        .unwrap();
    let file = folder(tmp.path(), "output").join("file.json");
    let mut keys = DeviceFile::keymap(&src).unwrap();
    keys.read::<SavedKeymap>().unwrap();
    keys.commit(&SavedKeymap {
        scheme: "iris".into(),
        payload: "bad".into(),
    })
    .unwrap();
    let all = BackupSections::default();
    assert_eq!(
        export_selective(&source, &file, all, None, CHECKS),
        Err(DbError::Corrupt)
    );
    let other = SelectionChecks {
        shortcuts: |_| true,
        preset: |_| true,
    };
    source
        .set_favorite(
            source.session_id(),
            "https://example.test/media?auth=hidden",
            true,
        )
        .unwrap();
    assert_eq!(
        export_selective(&source, &file, all, None, other),
        Err(DbError::Corrupt)
    );
    assert!(!file.exists());
    let sections = BackupSections {
        bookmarks: false,
        ..all
    };
    export_selective(
        &source,
        &file,
        sections,
        Some("unsupported layout".into()),
        other,
    )
    .unwrap();
    let dst = Profile::open(&folder(tmp.path(), "target"), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&dst).unwrap();
    for pick in [
        BackupSections {
            shortcuts: false,
            ..sections
        },
        BackupSections {
            presets: false,
            ..sections
        },
    ] {
        assert_eq!(
            restore_selective(&mut db, &file, pick),
            Err(DbError::Corrupt)
        );
    }
    let root = dst.root().unwrap();
    assert!(!root.join("keymap.json").exists() && !root.join("settings.toml").exists());
    fs::write(root.join("keymap.json"), b"{broken").unwrap();
    let only_settings = BackupSections {
        presets: false,
        shortcuts: false,
        ..sections
    };
    restore_selective(&mut db, &file, only_settings).unwrap();
    assert_eq!(fs::read(root.join("keymap.json")).unwrap(), b"{broken");
    assert_eq!(Config::open(&dst).unwrap().preferences().seek_step, 12.);
}
