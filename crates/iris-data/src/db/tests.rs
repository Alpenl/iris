use super::*;
use crate::ProfileMode;
use std::fs;
use tempfile::TempDir;

fn profile(dir: &TempDir) -> Profile {
    Profile::open(dir.path(), ProfileMode::Normal).unwrap()
}

fn change<'a>(c: Collection, key: &'a str, expected: Option<u64>, value: &'a [u8]) -> Change<'a> {
    Change {
        collection: c,
        key,
        expected,
        value,
    }
}

fn setup() -> (TempDir, Profile) {
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
    (dir, p)
}

fn put<'a>(collection: Collection, key: &'a str, value: &'a [u8]) -> Change<'a> {
    change(collection, key, None, value)
}

fn val(db: &Database<'_>, c: Collection, k: &str) -> Vec<u8> {
    db.get(c, k).unwrap().unwrap().value
}

#[test]
fn stale_last_change_rolls_back_queue_and_revision() {
    let (dir, p) = setup();
    let mut db = Database::open(&p).unwrap();
    assert_eq!(Database::open(&p).err(), Some(DbError::Busy));
    let session = db.session_id();
    let first = put(Collection::Progress, "a", b"10");
    assert_eq!(db.commit(session, &[first]), Ok(1));
    let queue = put(Collection::Queue, "selection", b"a");
    assert_eq!(db.commit(session, &[queue, first]), Err(DbError::Conflict));
    assert_eq!(db.get(Collection::Queue, "selection"), Ok(None));
    assert_eq!(db.revision(), Ok(1));
    let update = change(Collection::Progress, "a", Some(1), b"20");
    assert_eq!(db.commit(session, &[queue, update]), Ok(2));
    assert_eq!(db.commit(session, &[update]), Err(DbError::Conflict));
    drop(db);
    drop(p);

    let reopened = profile(&dir);
    let mut db = Database::open(&reopened).unwrap();
    assert_eq!(
        db.get(Collection::Queue, "selection")
            .unwrap()
            .unwrap()
            .revision,
        2
    );
    assert_eq!(val(&db, Collection::Progress, "a"), b"20");
    let late = change(Collection::Progress, "a", Some(2), b"10");
    assert_eq!(db.commit(session, &[late]), Err(DbError::Stale));
    assert_eq!(db.revision(), Ok(2));
}

#[test]
fn invalid_batches_and_literal_prefixes() {
    let (_dir, p) = setup();
    let mut db = Database::open(&p).unwrap();
    let session = db.session_id();
    let row = |key| put(Collection::Library, key, b"x");
    assert_eq!(db.commit(session, &[]), Err(DbError::Invalid));
    for key in ["", "a\0b"] {
        assert_eq!(db.commit(session, &[row(key)]), Err(DbError::Invalid));
    }
    assert_eq!(
        db.commit(session, &[row("a"), row("a")]),
        Err(DbError::Invalid)
    );
    let seed = [row("a"), row("A%_一"), row("A%_二"), row("Axx三")];
    assert_eq!(db.commit(session, &seed), Ok(1));
    assert_eq!(db.list(Collection::Library, "A%_").unwrap().len(), 2);
    let page = db.list_page(Collection::Library, "A%_", None, 1).unwrap();
    assert_eq!(page[0].0, "A%_一");
    let next = db
        .list_page(Collection::Library, "A%_", Some(&page[0].0), 1)
        .unwrap();
    assert_eq!(next[0].0, "A%_二");
    assert!(db.list(Collection::Notes, "").unwrap().is_empty());
    assert_eq!(
        db.list_page(Collection::Library, "", None, 0),
        Err(DbError::Limit)
    );
}

#[test]
fn existing_empty_damaged_and_future_files_stay_untouched() {
    let (_dir, p) = setup();
    let path = p.checked_file(FILE).unwrap();
    for content in [&b""[..], b"truncated"] {
        fs::write(&path, content).unwrap();
        assert_eq!(Database::open(&p).err(), Some(DbError::Corrupt));
        assert_eq!(fs::read(&path).unwrap(), content);
    }
    fs::remove_file(&path).unwrap();
    drop(Database::open(&p).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version = 999")
        .unwrap();
    let original = fs::read(&path).unwrap();
    assert_eq!(Database::open(&p).err(), Some(DbError::Unsupported));
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn restore_is_consistent_same_profile_and_create_only() {
    let (dir, p) = setup();
    let (path, snapshot) = (
        p.checked_file(FILE).unwrap(),
        dir.path().join("snapshot.sqlite3"),
    );
    let mut db = Database::open(&p).unwrap();
    db.commit(p.session_id(), &[put(Collection::Notes, "summary", b"a")])
        .unwrap();
    assert_eq!(db.backup(&snapshot), Ok(1));
    let op = change(Collection::Notes, "summary", Some(1), b"b");
    db.commit(p.session_id(), &[op]).unwrap();
    assert_eq!(db.backup(&snapshot), Err(DbError::Conflict));
    drop(db);
    assert_eq!(
        Database::restore(&p, &snapshot).err(),
        Some(DbError::Conflict)
    );
    assert_eq!(Database::open(&p).unwrap().revision(), Ok(2));
    let (_other, other_profile) = setup();
    assert_eq!(
        Database::restore(&other_profile, &snapshot).err(),
        Some(DbError::Stale)
    );
    assert!(!other_profile.checked_file(FILE).unwrap().exists());
    fs::remove_file(&path).unwrap();
    let restored = Database::restore(&p, &snapshot).unwrap();
    assert_eq!(restored.revision(), Ok(1));
    assert_eq!(val(&restored, Collection::Notes, "summary"), b"a");
}

#[test]
fn data_and_error_debug_output_omit_private_contents() {
    let record = Record {
        revision: 8,
        value: b"private".to_vec(),
    };
    assert_eq!(format!("{record:?}"), "Record { revision: 8, bytes: 7 }");
    let error = io::Error::new(io::ErrorKind::PermissionDenied, "private");
    assert_eq!(DbError::from(error), DbError::ReadOnly);
}

#[test]
fn reject_impossible_revisions_and_excessive_batches_before_writing() {
    assert_eq!(sql_int(u64::MAX), Err(DbError::Limit));
    assert_eq!(from_sql_int(-1), Err(DbError::Corrupt));
    assert_eq!(from_sql_int(i64::MAX).and_then(sql_int), Ok(i64::MAX));
    let large_key = "x".repeat(4097);
    let base = put(Collection::Queue, "k", &[]);
    assert_eq!(
        validate(&[Change {
            key: &large_key,
            ..base
        }]),
        Err(DbError::Limit)
    );
    for exp in [0, i64::MAX as u64 + 1] {
        assert_eq!(
            validate(&[Change {
                expected: Some(exp),
                ..base
            }]),
            Err(DbError::Invalid)
        );
    }
    assert_eq!(validate(&vec![base; BATCH_ROWS + 1]), Err(DbError::Limit));
    assert_eq!(
        validate(&[
            base,
            Change {
                collection: Collection::Progress,
                ..base
            }
        ]),
        Ok(())
    );
}

#[test]
fn sqlite_full_aborts_queue_and_markers() {
    let (_dir, p) = setup();
    let mut db = Database::open(&p).unwrap();
    db.conn.execute_batch("PRAGMA max_page_count=1").unwrap();
    let bytes = vec![1; 256 * 1024];
    let ops = [
        put(Collection::Queue, "active", b"1"),
        put(Collection::Library, "b", &bytes),
    ];
    assert_eq!(db.commit(p.session_id(), &ops), Err(DbError::Storage));
    assert_eq!(db.revision(), Ok(0));
    assert!(db.list(Collection::Queue, "").unwrap().is_empty());
    assert_eq!(schema::inspect(&db.conn, p.id()), Ok((schema::VERSION, 0)));
}

#[test]
fn interrupted_schema_upgrade_preserves_original_and_retry_retains_v1_backup() {
    let (_dir, p) = setup();
    let path = p.checked_file(FILE).unwrap();
    let mut v1 = Connection::open(&path).unwrap();
    schema::create(&mut v1, p.id()).unwrap();
    let seed_sql = "INSERT INTO records VALUES(1,'media',4,X'0102'); UPDATE state SET revision=4;";
    v1.execute_batch(seed_sql).unwrap();
    let original = fs::read(&path).unwrap();
    assert_eq!(
        schema::upgrade(&mut v1, p.id(), || Err(DbError::Stale)),
        Err(DbError::Stale)
    );
    assert_eq!(schema::inspect(&v1, p.id()), Ok((1, 4)));
    drop(v1);
    assert_eq!(fs::read(&path).unwrap(), original);

    let mut db = Database::open(&p).unwrap();
    assert_eq!(db.revision(), Ok(4));
    assert_eq!(val(&db, Collection::Library, "media"), [1, 2]);
    let update = change(Collection::Library, "media", Some(4), b"new");
    assert_eq!(db.commit(p.session_id(), &[update]), Ok(5));
    drop(db);
    drop(Database::open(&p).unwrap());
    let backups: Vec<_> = p
        .root()
        .unwrap()
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("library-before-upgrade-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    let ro = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let backup = Connection::open_with_flags(&backups[0], ro).unwrap();
    assert_eq!(schema::inspect(&backup, p.id()), Ok((1, 4)));
    let sql = "SELECT value FROM records WHERE key='media'";
    let value: Vec<u8> = backup.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(value, [1, 2]);
}

#[test]
fn broken_local_revision_or_foreign_trigger_blocks_writes() {
    let trig = "CREATE TRIGGER injected AFTER UPDATE ON records BEGIN DELETE FROM state; END";
    for (sql, reason) in [
        ("DELETE FROM changes", DbError::Corrupt),
        (trig, DbError::Unsupported),
    ] {
        let (_dir, p) = setup();
        let path = p.checked_file(FILE).unwrap();
        let mut db = Database::open(&p).unwrap();
        db.commit(p.session_id(), &[put(Collection::Queue, "key", b"1")])
            .unwrap();
        drop(db);
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        let original = fs::read(&path).unwrap();
        assert_eq!(Database::open(&p).err(), Some(reason));
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}

#[test]
fn orphan_journal_is_never_applied_to_a_new_database() {
    let (_dir, p) = setup();
    let journal = p.checked_file("library.sqlite3-journal").unwrap();
    fs::write(&journal, b"interrupted").unwrap();
    assert_eq!(Database::open(&p).err(), Some(DbError::ReadOnly));
    assert!(!p.checked_file(FILE).unwrap().exists());
    assert_eq!(fs::read(&journal).unwrap(), b"interrupted");
}

#[cfg(unix)]
#[test]
fn replacing_the_open_file_detaches_the_writer() {
    let (dir, p) = setup();
    let path = p.checked_file(FILE).unwrap();
    let mut db = Database::open(&p).unwrap();
    let replacement = dir.path().join("different");
    fs::write(&replacement, b"untouched").unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert_eq!(
        db.commit(p.session_id(), &[put(Collection::Library, "k", b"v")]),
        Err(DbError::Stale)
    );
    assert_eq!(db.revision(), Err(DbError::Stale));
    assert_eq!(fs::read(&path).unwrap(), b"untouched");
}

#[test]
fn failed_last_owner_check_aborts_transaction_and_snapshot_publication() {
    let (dir, p) = setup();
    let mut db = Database::open(&p).unwrap();
    let marker = put(Collection::TimeMarkers, "a", b"1");
    assert_eq!(
        schema::commit(&mut db.conn, p.id(), &[marker], None, &[], || Err(
            DbError::Stale
        )),
        Err(DbError::Stale)
    );
    assert_eq!(schema::inspect(&db.conn, p.id()), Ok((schema::VERSION, 0)));
    let destination = dir.path().join("late.sqlite3");
    assert_eq!(
        files::snapshot(&db.conn, &destination, &p, |_| Err(DbError::Stale)),
        Err(DbError::Stale)
    );
    assert!(!destination.exists());
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[test]
fn final_review_cannot_publish_a_truncated_or_replaced_sqlite_image() {
    let (dir, p) = setup();
    let mut db = Database::open(&p).unwrap();
    db.commit(
        p.session_id(),
        &[put(Collection::Queue, "selected", b"yes")],
    )
    .unwrap();
    let destination = dir.path().join("archive.sqlite3");
    let truncated = db.backup_checked(&destination, |staged| {
        fs::write(staged, b"truncated")?;
        Ok(())
    });
    assert_eq!(truncated, Err(DbError::Stale));
    assert!(!destination.exists());
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    let mut replaced = None;
    let prior = dir.path().join("displaced");
    let swapped = db.backup_checked(&destination, |staged| {
        fs::rename(staged, &prior)?;
        fs::write(staged, b"another file")?;
        replaced = Some(staged.to_owned());
        Ok(())
    });
    assert_eq!(swapped, Err(DbError::Stale));
    assert_eq!(fs::read(replaced.unwrap()).unwrap(), b"another file");
    assert!(!destination.exists());
    assert_eq!(db.revision(), Ok(1));
    assert_eq!(db.backup(&destination), Ok(1));
}

#[test]
fn final_restore_review_rechecks_the_staged_database_before_install() {
    let (dir, p) = setup();
    let db = Database::open(&p).unwrap();
    let source = dir.path().join("source.sqlite3");
    db.backup(&source).unwrap();
    drop(db);
    let root = p.root().unwrap();
    fs::rename(root.join(FILE), dir.path().join("saved.sqlite3")).unwrap();
    let result = Database::restore_checked(&p, &source, || {
        for entry in root.read_dir()? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("library-stage-")
            {
                fs::write(entry.path(), b"truncated")?;
            }
        }
        Ok(())
    });
    assert_eq!(result.err(), Some(DbError::Stale));
    assert!(!root.join(FILE).exists());
    assert_eq!(Database::restore(&p, &source).unwrap().revision(), Ok(0));
}

#[test]
fn snapshot_cannot_publish_an_active_journal() {
    let (_dir, p) = setup();
    let db = Database::open(&p).unwrap();
    let journal = p.checked_file("library.sqlite3-journal").unwrap();
    assert_eq!(db.backup(&journal), Err(DbError::Invalid));
    assert!(!journal.exists());
}

#[test]
fn reject_an_unrecognized_trailer_that_sqlite_backup_would_drop() {
    let (_dir, p) = setup();
    let path = p.checked_file(FILE).unwrap();
    drop(Database::open(&p).unwrap());
    let mut original = fs::read(&path).unwrap();
    original.extend_from_slice(b"unknown-extension");
    fs::write(&path, &original).unwrap();
    assert_eq!(Database::open(&p).err(), Some(DbError::Corrupt));
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn exhausted_revision_never_wraps_or_changes_the_record() {
    let (_dir, p) = setup();
    let path = p.checked_file(FILE).unwrap();
    drop(Database::open(&p).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "BEGIN IMMEDIATE;
         INSERT INTO records VALUES(1,'last',9223372036854775807,X'01');
         INSERT INTO changes VALUES(1,'last',9223372036854775807,NULL);
         UPDATE state SET revision=9223372036854775807;
         COMMIT;",
        )
        .unwrap();
    let mut db = Database::open(&p).unwrap();
    let last = i64::MAX.unsigned_abs();
    let update = change(Collection::Library, "last", Some(last), b"new");
    assert_eq!(db.commit(p.session_id(), &[update]), Err(DbError::Limit));
    assert_eq!(db.revision(), Ok(last));
    assert_eq!(val(&db, Collection::Library, "last"), [1]);
}

#[test]
fn diagnostics_cannot_create_migrate_or_write_records() {
    let dir = TempDir::new().unwrap();
    let profile = profile(&dir);
    let root = profile.root().unwrap();
    let path = root.join(FILE);
    for open in [Database::open_current, Database::open_read_only] {
        assert!(open(&profile).is_err());
        assert!(!path.exists() && !root.join("library.writer").exists());
    }
    fs::File::create_new(root.join("library.writer")).unwrap();
    let mut old = Connection::open(&path).unwrap();
    schema::create(&mut old, profile.id()).unwrap();
    drop(old);
    let original = fs::read(&path).unwrap();
    assert_eq!(
        Database::open_read_only(&profile).err(),
        Some(DbError::Unsupported)
    );
    assert_eq!(
        Database::open_current(&profile).err(),
        Some(DbError::Unsupported)
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    drop(Database::open(&profile).unwrap());
    let before = fs::read(&path).unwrap();
    let mut reader = Database::open_read_only(&profile).unwrap();
    let row = change(Collection::Library, "active", None, b"one");
    assert_eq!(
        reader.commit(profile.session_id(), &[row]),
        Err(DbError::ReadOnly)
    );
    assert_eq!(reader.revision(), Ok(0));
    assert_eq!(Database::open_current(&profile).err(), Some(DbError::Busy));
    drop(reader);
    assert_eq!(fs::read(&path).unwrap(), before);
    let mut writer = Database::open_current(&profile).unwrap();
    assert_eq!(writer.commit(profile.session_id(), &[row]), Ok(1));
    drop(writer);
    assert_eq!(
        Database::open_read_only(&profile).unwrap().revision(),
        Ok(1)
    );
}

#[test]
fn clear_progress_and_recent_only_delete_their_namespaces_and_keep_schema_valid() {
    let (_dir, profile) = setup();
    let s = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    assert_eq!((db.clear_progress(s), db.clear_recent(s)), (Ok(0), Ok(0)));
    assert_eq!(
        db.delete_prefix(s, Collection::Progress, ""),
        Err(DbError::Invalid)
    );
    assert_eq!(
        db.delete_prefix(s.wrapping_add(1), Collection::Progress, "progress/"),
        Err(DbError::Stale)
    );
    let seed = [
        put(Collection::Progress, "folder-skip/v1/abc", b"skip"),
        put(Collection::Progress, "viewer-passage/v1/def", b"mark"),
        put(Collection::Progress, "progress/1/1/1", b"p1"),
        put(Collection::Queue, "selected", b"sel"),
        put(Collection::Queue, "download/1", b"dl"),
        put(Collection::Queue, "recent/a", b"ra"),
    ];
    db.commit(s, &seed).unwrap();
    db.commit(s, &[put(Collection::Progress, "progress/1/2/1", b"p2")])
        .unwrap();
    assert_eq!(db.count_prefix(Collection::Progress, "progress/"), Ok(2));
    assert_eq!(db.count_prefix(Collection::Queue, "recent/"), Ok(1));
    assert_eq!(db.count_prefix(Collection::Progress, "prog%"), Ok(0));
    drop(db);
    let mut reader = Database::open_read_only(&profile).unwrap();
    assert_eq!(reader.clear_progress(s), Err(DbError::ReadOnly));
    drop(reader);
    let mut db = Database::open_current(&profile).unwrap();
    assert_eq!(db.clear_progress(s), Ok(2));
    assert_eq!(db.count_prefix(Collection::Progress, "progress/"), Ok(0));
    assert_eq!(db.revision(), Ok(3));
    for k in ["folder-skip/v1/abc", "viewer-passage/v1/def"] {
        assert!(db.get(Collection::Progress, k).unwrap().is_some());
    }
    assert_eq!(db.clear_recent(s), Ok(1));
    assert_eq!(db.count_prefix(Collection::Queue, "recent/"), Ok(0));
    assert_eq!(db.revision(), Ok(4));
    for k in ["selected", "download/1"] {
        assert!(db.get(Collection::Queue, k).unwrap().is_some());
    }
    assert_eq!(db.clear_progress(s), Ok(0));
    assert_eq!(db.revision(), Ok(4));
    drop(db);
    let reopened = Database::open_current(&profile).unwrap();
    assert_eq!(reopened.revision(), Ok(4));
    assert_eq!(reopened.list(Collection::Progress, "").unwrap().len(), 2);
    assert_eq!(reopened.list(Collection::Queue, "").unwrap().len(), 2);
}

#[test]
fn prune_missing_and_favorites_are_exact_transactional_and_fail_closed() {
    let (_dir, profile) = setup();
    let s = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    let seed = [
        put(Collection::Queue, "recent/1", b"/missing/a.mkv"),
        put(Collection::Queue, "recent/2", b"/live/b.mkv"),
        put(
            Collection::Queue,
            "recent/3",
            b"https://example.invalid/stream.mp4",
        ),
        put(Collection::Progress, "progress/1/1/1", b"\x01binary-resume"),
        put(
            Collection::Progress,
            "progress/1/2/1",
            b"file:///missing/c.mkv",
        ),
        put(
            Collection::Progress,
            "folder-skip/v1/abc",
            b"/missing/d.mkv",
        ),
    ];
    db.commit(s, &seed).unwrap();
    assert_eq!(db.prune_missing(s, |t| t.contains("/missing/")), Ok(2));
    assert_eq!(db.count_prefix(Collection::Queue, "recent/"), Ok(2));
    assert_eq!(db.count_prefix(Collection::Progress, "progress/"), Ok(1));
    assert!(
        db.get(Collection::Progress, "folder-skip/v1/abc")
            .unwrap()
            .is_some()
    );
    assert_eq!(db.prune_missing(s, |t| t.contains("/missing/")), Ok(0));
    assert_eq!(
        db.prune_missing(s.wrapping_add(1), |_| true),
        Err(DbError::Stale)
    );

    assert_eq!(db.set_favorite(s, "a.mkv", true), Ok(true));
    assert_eq!(db.set_favorite(s, "a.mkv", true), Ok(false));
    assert_eq!(db.set_favorite(s, "a.mkv2", true), Ok(true));
    assert_eq!(
        (db.is_favorite("a.mkv"), db.is_favorite("a.mkv2")),
        (Ok(true), Ok(true))
    );
    assert_eq!(db.list_favorites().unwrap(), vec!["a.mkv", "a.mkv2"]);
    assert_eq!(db.set_favorite(s, "a.mkv", false), Ok(true));
    assert_eq!(db.set_favorite(s, "a.mkv", false), Ok(false));
    assert_eq!(
        (db.is_favorite("a.mkv"), db.is_favorite("a.mkv2")),
        (Ok(false), Ok(true))
    );
    assert_eq!(db.set_favorite(s, "bad\nuri", true), Err(DbError::Invalid));
    assert_eq!(
        db.set_favorite(s.wrapping_add(1), "x", true),
        Err(DbError::Stale)
    );
    drop(db);
    assert_eq!(
        Database::open_current(&profile)
            .unwrap()
            .list_favorites()
            .unwrap(),
        ["a.mkv2"]
    );
}

#[test]
fn prune_missing_includes_windows_drive_and_verbatim_progress_paths() {
    let (_dir, profile) = setup();
    let s = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    let seed = [
        put(Collection::Progress, "progress/1/1/1", b"\x01binary-resume"),
        put(Collection::Progress, "progress/1/2/1", br"C:\missing\a.mkv"),
        put(
            Collection::Progress,
            "progress/1/3/1",
            br"\\?\C:\missing\b.mkv",
        ),
        put(Collection::Progress, "progress/1/4/1", b"C:/missing/c.mkv"),
        put(
            Collection::Progress,
            "progress/1/5/1",
            b"file:///C:/missing/d.mkv",
        ),
        put(
            Collection::Progress,
            "progress/1/6/1",
            br"\\server\share\missing\e.mkv",
        ),
        put(
            Collection::Progress,
            "folder-skip/v1/win",
            br"C:\missing\skip.mkv",
        ),
    ];
    db.commit(s, &seed).unwrap();
    assert_eq!(db.prune_missing(s, |t| t.contains("missing")), Ok(4));
    assert_eq!(db.count_prefix(Collection::Progress, "progress/"), Ok(2));
    assert!(
        db.get(Collection::Progress, "progress/1/1/1")
            .unwrap()
            .is_some()
    );
    assert!(
        db.get(Collection::Progress, "progress/1/6/1")
            .unwrap()
            .is_some()
    );
    assert!(
        db.get(Collection::Progress, "folder-skip/v1/win")
            .unwrap()
            .is_some()
    );
}

#[test]
fn local_uri_missing_parses_windows_and_unix_paths_and_fails_closed_on_io_errors() {
    // Windows local disk paths and file:// URIs (platform-independent).
    for (raw, want) in [
        (r"C:\missing\a.mkv", r"C:\missing\a.mkv"),
        ("C:/missing/a.mkv", "C:/missing/a.mkv"),
        (r"\\?\C:\missing\a.mkv", r"\\?\C:\missing\a.mkv"),
        ("file:///C:/missing/a%20b.mkv", r"C:\missing\a b.mkv"),
        (
            "FILE://LOCALHOST/c:/missing/%E7%8C%AB.mkv",
            r"c:\missing\猫.mkv",
        ),
        ("file:///C%3A/missing/a.mkv", r"C:\missing\a.mkv"),
    ] {
        assert_eq!(
            parse_local_path_for(raw, true).as_deref(),
            Some(want),
            "{raw}"
        );
        assert!(
            local_uri_missing_with(raw, true, |p| {
                assert_eq!(p, Path::new(want));
                Ok(false)
            }),
            "{raw} should prune on NotFound"
        );
        assert!(
            !local_uri_missing_with(raw, true, |_| Ok(true)),
            "{raw} should keep when present"
        );
        assert!(
            !local_uri_missing_with(raw, true, |_| Err(io::Error::from(
                io::ErrorKind::PermissionDenied
            ))),
            "{raw} must preserve on PermissionDenied"
        );
        assert!(
            !local_uri_missing_with(raw, true, |_| Err(io::Error::other("volume unavailable"))),
            "{raw} must preserve on transient I/O error"
        );
    }

    // Windows non-local / malformed inputs must never be pruned.
    for raw in [
        "",
        "relative\\a.mkv",
        r"C:relative.mkv",
        r"\root-relative\a.mkv",
        "/unix/missing.mkv",
        r"\\server\share\a.mkv",
        r"\\?\UNC\server\share\a.mkv",
        r"\\.\PhysicalDrive0",
        r"\\?\C:/mixed/slash.mkv",
        "file:///missing/no-drive.mkv",
        "file:///C:",
        "file:///C|/missing/a.mkv",
        "file://remote/C:/missing/a.mkv",
        "file://user@localhost/C:/missing/a.mkv",
        "file:///C:/missing/a.mkv?query=1",
        "file:///C:/missing/a.mkv#frag",
        "file:///C:/missing/%2e%2e/a.mkv",
        "file:///C:/missing/bad%+3.mkv",
        r"C:\missing\..\a.mkv",
        "https://example.invalid/stream.mp4",
    ] {
        assert_eq!(parse_local_path_for(raw, true), None, "{raw}");
        assert!(!local_uri_missing_with(raw, true, |_| Ok(false)), "{raw}");
    }

    // Unix local paths and file:// URIs (platform-independent).
    for (raw, want) in [
        ("/missing/a.mkv", "/missing/a.mkv"),
        ("file:///missing/a%20%231.mkv", "/missing/a #1.mkv"),
        ("FILE://LOCALHOST/missing/%E7%8C%AB.mkv", "/missing/猫.mkv"),
    ] {
        assert_eq!(
            parse_local_path_for(raw, false).as_deref(),
            Some(want),
            "{raw}"
        );
        assert!(local_uri_missing_with(raw, false, |_| Ok(false)), "{raw}");
        assert!(!local_uri_missing_with(raw, false, |_| Ok(true)), "{raw}");
        assert!(
            !local_uri_missing_with(raw, false, |_| Err(io::Error::from(
                io::ErrorKind::PermissionDenied
            ))),
            "{raw}"
        );
    }

    // Unix non-local / malformed / Windows-only inputs must never be pruned.
    for raw in [
        "",
        "relative/a.mkv",
        r"C:\missing\a.mkv",
        "//server/share/a.mkv",
        "file:////server/share/a.mkv",
        "file:///%2Fserver/share/a.mkv",
        "file://remote/missing/a.mkv",
        "file:///missing/bad%00.mkv",
        "file:///missing/bad%+3.mkv",
        "file:///missing/a.mkv?x=1",
        "file:///missing/a.mkv#t=10",
        "/missing/../a.mkv",
        "https://example.invalid/stream.mp4",
    ] {
        assert_eq!(parse_local_path_for(raw, false), None, "{raw}");
        assert!(!local_uri_missing_with(raw, false, |_| Ok(false)), "{raw}");
    }
}

#[test]
fn prune_missing_with_real_filesystem_preserves_existing_and_inaccessible_records() {
    let (dir, profile) = setup();
    let root = dir.path().canonicalize().unwrap();
    let live = root.join("live.mkv");
    let missing = root.join("absent.mkv");
    fs::write(&live, b"ok").unwrap();

    let s = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    let mut seed = vec![
        (
            Collection::Queue,
            "recent/live",
            live.to_str().unwrap().as_bytes().to_vec(),
        ),
        (
            Collection::Queue,
            "recent/missing",
            missing.to_str().unwrap().as_bytes().to_vec(),
        ),
        (
            Collection::Queue,
            "recent/remote",
            b"https://example.invalid/stream.mp4".to_vec(),
        ),
        (
            Collection::Progress,
            "progress/1/1/1",
            b"\x01binary-resume".to_vec(),
        ),
        (
            Collection::Progress,
            "progress/1/2/1",
            missing.to_str().unwrap().as_bytes().to_vec(),
        ),
    ];

    #[cfg(unix)]
    struct RestoreMode(std::path::PathBuf);
    #[cfg(unix)]
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    #[cfg(unix)]
    let (_restore, locked_checked) = {
        use std::os::unix::fs::PermissionsExt;
        let locked_dir = root.join("locked");
        fs::create_dir(&locked_dir).unwrap();
        let protected = locked_dir.join("secret.mkv");
        fs::write(&protected, b"valid").unwrap();
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();
        let restore = RestoreMode(locked_dir);
        let denied = matches!(
            protected.try_exists(),
            Err(ref e) if e.kind() == io::ErrorKind::PermissionDenied
        );
        if denied {
            let raw = protected.to_str().unwrap();
            assert!(!local_uri_missing(raw));
            assert!(!local_uri_missing(&format!("file://{raw}")));
            seed.push((Collection::Queue, "recent/locked", raw.as_bytes().to_vec()));
            seed.push((
                Collection::Progress,
                "progress/1/3/1",
                format!("file://{raw}").into_bytes(),
            ));
        }
        (restore, denied)
    };
    #[cfg(not(unix))]
    let locked_checked = false;

    let changes: Vec<_> = seed
        .iter()
        .map(|(col, key, value)| put(*col, key, value))
        .collect();
    db.commit(s, &changes).unwrap();

    assert_eq!(db.prune_missing(s, local_uri_missing), Ok(2));
    assert!(db.get(Collection::Queue, "recent/live").unwrap().is_some());
    assert!(
        db.get(Collection::Queue, "recent/missing")
            .unwrap()
            .is_none()
    );
    assert!(
        db.get(Collection::Queue, "recent/remote")
            .unwrap()
            .is_some()
    );
    assert!(
        db.get(Collection::Progress, "progress/1/1/1")
            .unwrap()
            .is_some()
    );
    assert!(
        db.get(Collection::Progress, "progress/1/2/1")
            .unwrap()
            .is_none()
    );
    if locked_checked {
        assert!(
            db.get(Collection::Queue, "recent/locked")
                .unwrap()
                .is_some()
        );
        assert!(
            db.get(Collection::Progress, "progress/1/3/1")
                .unwrap()
                .is_some()
        );
    }
}

fn recent_file(path: &str, time: u64) -> RecentFile<'_> {
    RecentFile {
        path,
        version: [3; 32],
        time,
    }
}

fn recent_entry(media: &str, path: &str, progress: Option<&[u8]>) -> Recent {
    Recent {
        path: path.into(),
        media: media.into(),
        version: "03".repeat(32),
        progress: progress.map(Vec::from),
    }
}

// Seed standalone recent data, including entries whose progress was cleared.
impl Database<'_> {
    fn touch_recent(
        &mut self,
        session: u64,
        media: &str,
        path: &str,
        now_ms: u64,
    ) -> Result<(), DbError> {
        self.write_records(
            session,
            &[],
            Some((media, recent_file(path, now_ms))),
            &[],
            || Ok(()),
        )
        .map(drop)
    }
}

#[test]
fn position_and_recent_file_share_revision_and_rollback_even_after_eviction() {
    let (_dir, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let s = db.session_id();
    let key = "progress/1/2/3";
    let position = put(Collection::Progress, key, b"30");
    let recent = Some(recent_file("/v/a.mkv", 100));
    assert_eq!(
        db.commit_progress(s, position, recent, || Err(DbError::Stale)),
        Err(DbError::Stale)
    );
    assert!(db.recent().unwrap().is_empty());
    assert_eq!(db.revision(), Ok(0));
    assert_eq!(db.commit_progress(s, position, recent, || Ok(())), Ok(1));
    assert_eq!(
        db.recent().unwrap(),
        [recent_entry("1/2/3", "/v/a.mkv", Some(b"30"))]
    );
    assert_eq!(
        db.list(Collection::Queue, "recent/").unwrap()[0].1.revision,
        1
    );
    let rewatch = change(Collection::Progress, key, Some(1), b"12");
    let moved = Some(recent_file("/v/moved.mkv", 200));
    assert_eq!(
        db.commit_progress(s, rewatch, moved, || Err(DbError::Stale)),
        Err(DbError::Stale)
    );
    assert_eq!(
        db.commit_progress(s, position, moved, || Ok(())),
        Err(DbError::Conflict)
    );
    assert_eq!(db.revision(), Ok(1));
    drop(db);
    let mut db = Database::open(&profile).unwrap();
    assert_eq!(
        db.recent().unwrap(),
        [recent_entry("1/2/3", "/v/a.mkv", Some(b"30"))]
    );
    assert_eq!(db.commit_progress(s, rewatch, moved, || Ok(())), Ok(2));
    assert_eq!(
        db.recent().unwrap(),
        [recent_entry("1/2/3", "/v/moved.mkv", Some(b"12"))]
    );
    assert_eq!(
        db.list(Collection::Queue, "recent/").unwrap()[0].1.revision,
        2
    );
    assert_eq!(
        schema::inspect(&db.conn, profile.id()),
        Ok((schema::VERSION, 2))
    );
}

#[test]
fn recent_write_failure_and_invalid_progress_namespace_never_publish_half_a_save() {
    let (_dir, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let s = db.session_id();
    let path = Some(recent_file("/v/item.mkv", 200));
    for invalid in [
        put(Collection::Progress, "progress/", b"p"),
        put(Collection::Progress, "folder/1", b"p"),
        put(Collection::Queue, "progress/1/2/3", b"p"),
    ] {
        assert_eq!(
            db.commit_progress(s, invalid, path, || Ok(())),
            Err(DbError::Invalid)
        );
    }
    assert_eq!(db.revision(), Ok(0));
    db.touch_recent(s, "1/2/3", "/v/max.mkv", u64::MAX).unwrap();
    let position = put(Collection::Progress, "progress/1/2/3", b"12");
    assert_eq!(
        db.commit_progress(s, position, path, || Ok(())),
        Err(DbError::Limit)
    );
    assert_eq!(db.revision(), Ok(1));
    assert_eq!(
        db.recent().unwrap(),
        [recent_entry("1/2/3", "/v/max.mkv", None)]
    );
    assert_eq!(db.get(Collection::Progress, position.key).unwrap(), None);
}

#[test]
fn a_recent_record_without_a_file_version_never_grants_a_preview_or_gets_rewritten() {
    let (_dir, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let session = db.session_id();
    let unknown = put(
        Collection::Queue,
        "recent/00000000000000000010/1/2/3",
        b"/v/cut.mkv",
    );
    let old = put(Collection::Progress, "progress/1/2/3", b"old");
    assert_eq!(db.commit(session, &[unknown, old]), Ok(1));
    assert!(db.recent().unwrap().is_empty());
    let fresh = put(Collection::Progress, "progress/1/2/4", b"new");
    let recent = Some(recent_file("/v/cut.mkv", 200));
    assert_eq!(db.commit_progress(session, fresh, recent, || Ok(())), Ok(2));
    drop(db);
    let db = Database::open_current(&profile).unwrap();
    assert_eq!(
        db.recent().unwrap(),
        [recent_entry("1/2/4", "/v/cut.mkv", Some(b"new"))]
    );
    for original in [old, unknown] {
        let raw = db.get(original.collection, original.key).unwrap().unwrap();
        assert_eq!(raw.value, original.value);
        assert_eq!(raw.revision, 1);
    }
}

#[test]
fn recent_files_are_ordered_unique_bounded_and_carry_progress() {
    let (_dir, profile) = setup();
    let s = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    db.commit(s, &[put(Collection::Progress, "progress/1/2/3", b"p")])
        .unwrap();
    db.touch_recent(s, "1/2/3", "/v/a.mkv", 100).unwrap();
    db.touch_recent(s, "1/4/5", "/v/b.mkv", 200).unwrap();
    db.touch_recent(s, "1/2/3", "/v/a.mkv", 50).unwrap();
    let exp = [
        recent_entry("1/2/3", "/v/a.mkv", Some(b"p")),
        recent_entry("1/4/5", "/v/b.mkv", None),
    ];
    assert_eq!(db.recent().unwrap(), exp);
    db.touch_recent(s, "1/4/6", "/v/b.mkv", 300).unwrap();
    assert_eq!(db.count_prefix(Collection::Queue, "recent/"), Ok(2));
    for i in 0..30 {
        db.touch_recent(s, &format!("2/{i}/1"), &format!("/v/{i}"), 400 + i)
            .unwrap();
    }
    let recent = db.recent().unwrap();
    assert_eq!(
        (recent.len(), recent[0].path.as_str()),
        (RECENT_LIMIT, "/v/29")
    );
    assert_eq!(db.clear_recent(s), Ok(RECENT_LIMIT));
}

#[test]
fn touch_recent_uses_exact_media_segment_exact_key_delete_and_guards_u64_max() {
    let (_dir, profile) = setup();
    let s = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    db.touch_recent(s, "1/2/3", "/v/first.mkv", 100).unwrap();
    let rev_before = db.revision().unwrap();
    db.touch_recent(s, "2/3", "/v/second.mkv", 200).unwrap();
    assert_eq!(db.revision().unwrap(), rev_before + 1);
    assert_eq!(
        db.recent().unwrap(),
        [
            recent_entry("2/3", "/v/second.mkv", None),
            recent_entry("1/2/3", "/v/first.mkv", None)
        ]
    );
    let short = progress::recent_key("1/2", 50, &[3; 32]);
    let longer = progress::recent_key("1/20", 50, &[3; 32]);
    let ops = [
        put(Collection::Queue, &short, b"/v/p1.mkv"),
        put(Collection::Queue, &longer, b"/v/p20.mkv"),
    ];
    db.commit(s, &ops).unwrap();
    db.touch_recent(s, "1/2", "/v/p1-new.mkv", 300).unwrap();
    let paths: Vec<_> = db.recent().unwrap().into_iter().map(|r| r.path).collect();
    assert!(paths.iter().any(|p| p == "/v/p20.mkv") && paths.iter().any(|p| p == "/v/p1-new.mkv"));
    assert!(!paths.iter().any(|p| p == "/v/p1.mkv"));
    db.touch_recent(s, "9/9/9", "/v/max.mkv", u64::MAX).unwrap();
    let rev_at_max = db.revision().unwrap();
    assert_eq!(
        db.touch_recent(s, "9/9/10", "/v/after-max.mkv", u64::MAX),
        Err(DbError::Limit)
    );
    assert_eq!(db.revision().unwrap(), rev_at_max);
    assert_eq!(
        schema::inspect(&db.conn, profile.id()),
        Ok((schema::VERSION, rev_at_max))
    );
}

#[cfg(unix)]
#[test]
fn set_favorite_remove_detaches_stale_handle_on_error() {
    let (dir, p) = setup();
    let (session, path) = (p.session_id(), p.checked_file(FILE).unwrap());
    let mut db = Database::open(&p).unwrap();
    assert_eq!(db.set_favorite(session, "film.mkv", true), Ok(true));
    let replacement = dir.path().join("replaced-db");
    fs::write(&replacement, b"untouched").unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert_eq!(
        db.set_favorite(session, "film.mkv", false),
        Err(DbError::Stale)
    );
    assert_eq!(db.revision(), Err(DbError::Stale));
    assert_eq!(fs::read(&path).unwrap(), b"untouched");
}

#[test]
fn prefix_upper_bound_and_revision_resync_are_exact_across_utf8_boundaries() {
    for (prefix, expected) in [
        ("", None),
        ("recent/", Some("recent0")),
        ("a\u{7F}", Some("a\u{80}")),
        ("\u{D7FF}", Some("\u{E000}")),
        ("\u{FFFF}", Some("\u{10000}")),
        ("a\u{10FFFF}", Some("b")),
        ("\u{10FFFF}\u{10FFFF}", None),
    ] {
        assert_eq!(schema::prefix_upper_bound(prefix).as_deref(), expected);
    }
    let (_dir, p) = setup();
    let s = p.session_id();
    let mut db = Database::open(&p).unwrap();
    let col = Collection::Library;
    let ops = [
        put(col, "\u{D7FF}a", b"1"),
        put(col, "\u{E000}a", b"2"),
        put(col, "\u{10FFFF}a", b"3"),
        put(col, "\u{10FFFF}b", b"4"),
    ];
    db.commit(s, &ops).unwrap();
    db.commit(s, &[put(col, "top/keep", b"5")]).unwrap();
    assert_eq!(db.count_prefix(col, "\u{D7FF}"), Ok(1));
    assert_eq!(db.count_prefix(col, "\u{10FFFF}"), Ok(2));
    assert_eq!(db.delete_prefix(s, col, "\u{D7FF}"), Ok(1));
    assert_eq!(db.revision(), Ok(3));
    assert_eq!(db.count_prefix(col, "\u{E000}"), Ok(1));
    assert_eq!(db.delete_prefix(s, col, "\u{10FFFF}"), Ok(2));
    assert_eq!(db.revision(), Ok(4));
    assert_eq!(db.delete_prefix(s, col, "top/"), Ok(1));
    assert_eq!(db.revision(), Ok(5));
    assert_eq!(schema::inspect(&db.conn, p.id()), Ok((schema::VERSION, 5)));
    // Deleting 0 matching rows is a no-op and leaves revision unchanged.
    assert_eq!(db.delete_prefix(s, col, "top/"), Ok(0));
    assert_eq!(db.revision(), Ok(5));
}

#[test]
fn ir039_counterexample_deletes_never_roll_back_revision_or_allow_cas_aba() {
    let (_dir, p) = setup();
    let s = p.session_id();
    let mut db = Database::open(&p).unwrap();
    assert_eq!(
        db.commit(s, &[put(Collection::Library, "base", b"1")]),
        Ok(1)
    );
    assert_eq!(
        db.commit(s, &[put(Collection::Queue, "recent/1", b"/missing/a.mkv")]),
        Ok(2)
    );
    assert_eq!(db.set_favorite(s, "top.mkv", true), Ok(true));
    assert_eq!(db.revision(), Ok(3));

    // Deleting the highest-revision record must advance revision, never roll back to 2.
    assert_eq!(db.set_favorite(s, "top.mkv", false), Ok(true));
    let after_unfav = db.revision().unwrap();
    assert!(
        after_unfav > 3,
        "state.revision rolled back or stalled: {after_unfav}"
    );
    assert_eq!(
        schema::inspect(&db.conn, p.id()),
        Ok((schema::VERSION, after_unfav))
    );

    // Subsequent commit must allocate a strictly greater revision (no CAS ABA reuse of 3).
    let next_rev = db
        .commit(s, &[put(Collection::Library, "after", b"2")])
        .unwrap();
    assert!(next_rev > after_unfav);
    assert_eq!(
        db.commit(s, &[change(Collection::Library, "after", Some(3), b"aba")]),
        Err(DbError::Conflict)
    );

    // Deleting the new highest record via delete_prefix also advances monotonically.
    assert_eq!(db.delete_prefix(s, Collection::Library, "after"), Ok(1));
    let after_del = db.revision().unwrap();
    assert!(after_del > next_rev);
    drop(db);
    assert_eq!(
        Database::open_current(&p).unwrap().revision(),
        Ok(after_del)
    );
}

#[test]
fn touch_recent_rejects_empty_nul_and_oversized_inputs_without_advancing_revision() {
    let (_dir, p) = setup();
    let mut db = Database::open(&p).unwrap();
    let s = db.session_id();
    for (media, path) in [("", "/a"), ("1/2", ""), ("a\0b", "/a"), ("1/2", "/a\0b")] {
        assert_eq!(db.touch_recent(s, media, path, 10), Err(DbError::Invalid));
    }
    let (big_m, big_p) = ("m".repeat(4070), "p".repeat(RECORD_BYTES + 1));
    assert_eq!(db.touch_recent(s, &big_m, "/a", 10), Err(DbError::Limit));
    assert_eq!(db.touch_recent(s, "1/2", &big_p, 10), Err(DbError::Limit));
    assert_eq!(db.revision(), Ok(0));
    db.touch_recent(s, "1/2", "/ok.mkv", 20).unwrap();
    assert_eq!(db.revision(), Ok(1));
}

#[test]
#[ignore]
fn bench_50k_hot_paths() {
    use crate::{
        annotations::Draft,
        backup,
        import::media::{self, Selection},
        library::LibraryIndex,
    };
    use iris_base::text::hex_encode;
    use iris_core::{
        annotations::{ColorLabel, NoteTarget, PhotoColorFilter, PhotoFilter, PhotoRatingFilter},
        library::{ContentId, ContentRevision, MediaKey, ProfileId},
    };
    use std::{hint::black_box as bb, time::Instant};
    fn run<T>(name: &str, mut f: impl FnMut() -> T) -> T {
        let t = Instant::now();
        let r = f();
        println!("DATA_BENCH {name}: {:?}", t.elapsed());
        r
    }
    let (dir, p) = setup();
    let mut db = Database::open(&p).unwrap();
    let (session, pid, n) = (db.session_id(), ProfileId(db.profile_id()), 50_000usize);
    let candidates: Vec<_> = (1..=n as u64)
        .map(|i| MediaKey {
            profile: pid,
            content: ContentId(i),
            revision: ContentRevision(1),
        })
        .collect();
    let filter = PhotoFilter {
        rating: PhotoRatingFilter::AtLeast(4),
        color: PhotoColorFilter::Label(ColorLabel::Green),
        hide_rejected: true,
    };
    run("filter_marks_50k_empty_x5", || {
        (0..5).for_each(|_| assert!(db.filter_marks(&candidates, filter).unwrap().is_empty()))
    });

    let mark_keys: Vec<_> = (1..=n).map(|i| format!("{i}.1")).collect();
    let mark_vals: Vec<_> = (1..=n)
        .map(|i| {
            let (r, c) = ((i % 6) as u8, if i % 5 == 0 { "\"green\"" } else { "null" });
            format!(r#"{{"rating":{r},"color":{c},"rejected":false,"versions":[1,1,0]}}"#)
                .into_bytes()
        })
        .collect();
    run("commit_50k_photo_marks", || {
        let ch: Vec<_> = (0..n)
            .map(|i| put(Collection::PhotoMarks, &mark_keys[i], &mark_vals[i]))
            .collect();
        db.commit(session, &ch).unwrap()
    });
    let matched = run("filter_marks_50k_x5", || {
        (0..5).fold(0, |_, _| {
            db.filter_marks(&candidates, filter).unwrap().len()
        })
    });
    assert!(matched > 0);

    let base_root = dir.path().canonicalize().unwrap();
    let folders: Vec<_> = (0..25)
        .map(|f| base_root.join(format!("media_dir_{f:02}")))
        .collect();
    let lib_keys: Vec<_> = (1..=n).map(|i| format!("entry/{i}")).collect();
    let lib_vals: Vec<_> = (1..=n)
        .map(|i| {
            let path = folders[i % folders.len()].join(format!("clip_{i:05}.mkv"));
            let mut d = [0u8; 32];
            d[..8].copy_from_slice(&(i as u64).to_le_bytes());
            let d_csv = d.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
            format!(
                r#"{{"revision":1,"location":{{"Local":{{"path":{path:?},"object":[1,{i}],"digest":[{d_csv}],"captured":null}}}},"title":"clip_{i:05}.mkv","available":true,"favorite":false,"bookmarked":false,"last_opened":null}}"#
            )
            .into_bytes()
        })
        .collect();
    let head = format!(r#"{{"profile":{},"count":{n}}}"#, pid.0).into_bytes();
    run("commit_50k_library_entries", || {
        let mut ch = Vec::with_capacity(n + 1);
        ch.push(put(Collection::Library, "head", &head));
        (0..n).for_each(|i| ch.push(put(Collection::Library, &lib_keys[i], &lib_vals[i])));
        db.commit(session, &ch).unwrap()
    });
    let lib = run("library_open_50k", || LibraryIndex::open(&db).unwrap());
    assert_eq!(bb(lib.view().len()), n);
    let mut d42 = [0u8; 32];
    d42[..8].copy_from_slice(&42u64.to_le_bytes());
    let hex42 = hex_encode(&d42);
    run("library_copies_50k_x5", || {
        let set = HashSet::from([hex42.as_str()]);
        (0..5).for_each(|_| assert_eq!(LibraryIndex::copies(&db, &set).unwrap().len(), 1));
    });

    drop(db);
    let db = run("database_reopen_inspect_100k_rows", || {
        Database::open_current(&p).unwrap()
    });
    let legacy = base_root.join("legacy_src");
    fs::create_dir(&legacy).unwrap();
    for l in [
        ".iris-instance.lock",
        ".iris-profile-restore.lock",
        "folder-skips.lock",
        "annotations.lock",
    ] {
        fs::write(legacy.join(l), []).unwrap();
    }
    let skip_val = serde_json::json!({"intro_seconds": 15, "outro_seconds": 30});
    let skip_map: serde_json::Map<_, _> = folders
        .iter()
        .map(|f| (f.to_str().unwrap().into(), skip_val.clone()))
        .collect();
    let skip_bytes =
        serde_json::to_vec(&serde_json::json!({"version": 1, "folders": skip_map})).unwrap();
    fs::write(legacy.join("folder-skips.json"), skip_bytes).unwrap();
    let res = run("import_folder_skips_50k_library", || {
        media::inspect(&legacy, &db, Selection::FolderSkips).unwrap()
    });
    assert_eq!(res.items, 25);

    let ann_val =
        serde_json::json!({"rating": 5, "color": "blue", "rejected": false, "markers": {}});
    let ann_map: serde_json::Map<_, _> = (1..=1000usize)
        .map(|i| {
            let p = folders[i % folders.len()].join(format!("clip_{i:05}.mkv"));
            (format!("file://{}", p.to_str().unwrap()), ann_val.clone())
        })
        .collect();
    fs::write(
        legacy.join("annotations.json"),
        serde_json::to_vec(&ann_map).unwrap(),
    )
    .unwrap();
    let res = run("import_annotations_1k_on_50k_library", || {
        media::inspect(&legacy, &db, Selection::Annotations).unwrap()
    });
    assert_eq!(res.items, 1000);
    drop(db);

    let (ndir, np) = setup();
    let mut ndb = Database::open(&np).unwrap();
    for i in 0..1500 {
        let mut d = Draft::new(&ndb, NoteTarget::General).unwrap();
        d.markdown = format!("# Note {i}\n光线笔记 section {i} body content with details.\n");
        d.save(&mut ndb).unwrap();
    }
    let snap_dir = ndir.path().canonicalize().unwrap().join("backup_snap");
    fs::create_dir(&snap_dir).unwrap();
    backup::preview_create(&ndb, &snap_dir)
        .unwrap()
        .create(&ndb)
        .unwrap();
    run("backup_preview_repair_1500_notes", || {
        assert_eq!(
            backup::preview_repair(&ndb, &snap_dir)
                .unwrap()
                .report()
                .notes,
            1500
        );
    });
    run("search_notes_1500_x10", || {
        let hits: usize = (0..10)
            .map(|_| ndb.search_notes("SECTION").unwrap().matches.len())
            .sum();
        assert_eq!(hits, 15_000);
    });
}
