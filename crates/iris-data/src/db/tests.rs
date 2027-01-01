use super::*;
use crate::ProfileMode;
use std::fs;
use tempfile::TempDir;

fn profile(dir: &TempDir) -> Profile {
    Profile::open(dir.path(), ProfileMode::Normal).unwrap()
}

fn change<'a>(
    collection: Collection,
    key: &'a str,
    expected: Option<u64>,
    value: &'a [u8],
) -> Change<'a> {
    Change {
        collection,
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

#[test]
fn stale_last_change_rolls_back_queue_and_revision() {
    let (dir, p) = setup();
    let mut db = Database::open(&p).unwrap();
    assert!(matches!(Database::open(&p), Err(DbError::Busy)));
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
    assert_eq!(
        db.get(Collection::Progress, "a").unwrap().unwrap().value,
        b"20"
    );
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
    assert_eq!(
        db.commit(
            session,
            &[row("a"), row("A%_一"), row("A%_二"), row("Axx三")]
        ),
        Ok(1)
    );
    assert_eq!(db.list(Collection::Library, "A%_").unwrap().len(), 2);
    let page = db.list_page(Collection::Library, "A%_", None, 1).unwrap();
    assert_eq!(page[0].0, "A%_一");
    assert_eq!(
        db.list_page(Collection::Library, "A%_", Some(&page[0].0), 1)
            .unwrap()[0]
            .0,
        "A%_二"
    );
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
        assert!(matches!(Database::open(&p), Err(DbError::Corrupt)));
        assert_eq!(fs::read(&path).unwrap(), content);
    }
    fs::remove_file(&path).unwrap();
    drop(Database::open(&p).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version = 999")
        .unwrap();
    let original = fs::read(&path).unwrap();
    assert!(matches!(Database::open(&p), Err(DbError::Unsupported)));
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn restore_is_consistent_same_profile_and_create_only() {
    let (dir, p) = setup();
    let path = p.checked_file(FILE).unwrap();
    let snapshot = dir.path().join("snapshot.sqlite3");
    let mut db = Database::open(&p).unwrap();
    db.commit(p.session_id(), &[put(Collection::Notes, "summary", b"a")])
        .unwrap();
    assert_eq!(db.backup(&snapshot), Ok(1));
    db.commit(
        p.session_id(),
        &[change(Collection::Notes, "summary", Some(1), b"b")],
    )
    .unwrap();
    assert_eq!(db.backup(&snapshot), Err(DbError::Conflict));
    drop(db);
    assert!(matches!(
        Database::restore(&p, &snapshot),
        Err(DbError::Conflict)
    ));
    assert_eq!(Database::open(&p).unwrap().revision(), Ok(2));
    let (_other, other_profile) = setup();
    assert!(matches!(
        Database::restore(&other_profile, &snapshot),
        Err(DbError::Stale)
    ));
    assert!(!other_profile.checked_file(FILE).unwrap().exists());
    fs::remove_file(&path).unwrap();
    let restored = Database::restore(&p, &snapshot).unwrap();
    assert_eq!(restored.revision(), Ok(1));
    assert_eq!(
        restored
            .get(Collection::Notes, "summary")
            .unwrap()
            .unwrap()
            .value,
        b"a"
    );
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
    let bytes = [];
    let large_key = "x".repeat(4097);
    let change = Change {
        collection: Collection::Queue,
        key: "k",
        expected: None,
        value: &bytes,
    };
    assert_eq!(
        validate(&[Change {
            key: &large_key,
            ..change
        }]),
        Err(DbError::Limit)
    );
    for expected in [0, i64::MAX as u64 + 1] {
        assert_eq!(
            validate(&[Change {
                expected: Some(expected),
                ..change
            }]),
            Err(DbError::Invalid)
        );
    }
    assert_eq!(validate(&vec![change; BATCH_ROWS + 1]), Err(DbError::Limit));
    assert_eq!(
        validate(&[
            change,
            Change {
                collection: Collection::Progress,
                ..change
            }
        ]),
        Ok(())
    );
}

#[test]
fn sqlite_full_aborts_queue_and_markers() {
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
    let mut db = Database::open(&p).unwrap();
    db.conn.execute_batch("PRAGMA max_page_count=1").unwrap();
    let bytes = vec![1; 256 * 1024];
    let queue = change(Collection::Queue, "active", None, b"1");
    let large = change(Collection::Library, "b", None, &bytes);
    assert_eq!(
        db.commit(p.session_id(), &[queue, large]),
        Err(DbError::Storage)
    );
    assert_eq!(db.revision(), Ok(0));
    assert!(db.list(Collection::Queue, "").unwrap().is_empty());
    assert_eq!(schema::inspect(&db.conn, p.id()), Ok((schema::VERSION, 0)));
}

#[test]
fn interrupted_schema_upgrade_preserves_original_and_retry_retains_v1_backup() {
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
    let path = p.checked_file(FILE).unwrap();
    let mut v1 = Connection::open(&path).unwrap();
    schema::create(&mut v1, p.id()).unwrap();
    v1.execute_batch(
        "INSERT INTO records VALUES(1,'media',4,X'0102'); UPDATE state SET revision=4;",
    )
    .unwrap();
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
    assert_eq!(
        db.get(Collection::Library, "media").unwrap().unwrap().value,
        [1, 2]
    );
    let update = change(Collection::Library, "media", Some(4), b"new");
    assert_eq!(db.commit(p.session_id(), &[update]), Ok(5));
    drop(db);
    drop(Database::open(&p).unwrap());
    let backups: Vec<_> = p
        .root()
        .unwrap()
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("library-before-upgrade-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    let backup =
        Connection::open_with_flags(&backups[0], rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    assert_eq!(schema::inspect(&backup, p.id()), Ok((1, 4)));
    let value: Vec<u8> = backup
        .query_row("SELECT value FROM records WHERE key='media'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(value, [1, 2]);
}

#[test]
fn broken_local_revision_or_foreign_trigger_blocks_writes() {
    for (sql, reason) in [
        ("DELETE FROM changes", DbError::Corrupt),
        (
            "CREATE TRIGGER injected AFTER UPDATE ON records BEGIN DELETE FROM state; END",
            DbError::Unsupported,
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let p = profile(&dir);
        let path = p.checked_file(FILE).unwrap();
        let mut db = Database::open(&p).unwrap();
        db.commit(
            p.session_id(),
            &[change(Collection::Queue, "key", None, b"1")],
        )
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
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
    let journal = p.checked_file("library.sqlite3-journal").unwrap();
    fs::write(&journal, b"interrupted").unwrap();
    assert_eq!(Database::open(&p).err(), Some(DbError::ReadOnly));
    assert!(!p.checked_file(FILE).unwrap().exists());
    assert_eq!(fs::read(&journal).unwrap(), b"interrupted");
}

#[cfg(unix)]
#[test]
fn replacing_the_open_file_detaches_the_writer() {
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
    let path = p.checked_file(FILE).unwrap();
    let mut db = Database::open(&p).unwrap();
    let replacement = dir.path().join("different");
    fs::write(&replacement, b"untouched").unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert_eq!(
        db.commit(
            p.session_id(),
            &[change(Collection::Library, "k", None, b"v")]
        ),
        Err(DbError::Stale)
    );
    assert_eq!(db.revision(), Err(DbError::Stale));
    assert_eq!(fs::read(&path).unwrap(), b"untouched");
}

#[test]
fn failed_last_owner_check_aborts_transaction_and_snapshot_publication() {
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
    let mut db = Database::open(&p).unwrap();
    let marker = change(Collection::TimeMarkers, "a", None, b"1");
    assert_eq!(
        schema::commit(&mut db.conn, p.id(), &[marker], || Err(DbError::Stale)),
        Err(DbError::Stale)
    );
    assert_eq!(schema::inspect(&db.conn, p.id()), Ok((schema::VERSION, 0)));
    let destination = dir.path().join("late.sqlite3");
    assert_eq!(
        files::snapshot(&db.conn, &destination, &p, || Err(DbError::Stale)),
        Err(DbError::Stale)
    );
    assert!(!destination.exists());
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[test]
fn snapshot_cannot_publish_an_active_journal() {
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
    let db = Database::open(&p).unwrap();
    let journal = p.checked_file("library.sqlite3-journal").unwrap();
    assert_eq!(db.backup(&journal), Err(DbError::Invalid));
    assert!(!journal.exists());
}

#[test]
fn reject_an_unrecognized_trailer_that_sqlite_backup_would_drop() {
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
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
    let dir = TempDir::new().unwrap();
    let p = profile(&dir);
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
    assert_eq!(
        db.get(Collection::Library, "last").unwrap().unwrap().value,
        [1]
    );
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
    assert!(matches!(
        Database::open_read_only(&profile),
        Err(DbError::Unsupported)
    ));
    assert!(matches!(
        Database::open_current(&profile),
        Err(DbError::Unsupported)
    ));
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
    assert!(matches!(
        Database::open_current(&profile),
        Err(DbError::Busy)
    ));
    drop(reader);
    assert_eq!(fs::read(&path).unwrap(), before);
    let mut writer = Database::open_current(&profile).unwrap();
    assert_eq!(writer.commit(profile.session_id(), &[row]), Ok(1));
    drop(writer);
    let reader = Database::open_read_only(&profile).unwrap();
    assert_eq!(reader.revision(), Ok(1));
}

#[test]
fn clear_progress_and_recent_only_delete_their_namespaces_and_keep_schema_valid() {
    let (_dir, profile) = setup();
    let session = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    assert_eq!(
        (db.clear_progress(session), db.clear_recent(session)),
        (Ok(0), Ok(0))
    );
    assert_eq!(
        db.delete_prefix(session, Collection::Progress, ""),
        Err(DbError::Invalid)
    );
    assert_eq!(
        db.delete_prefix(session.wrapping_add(1), Collection::Progress, "progress/"),
        Err(DbError::Stale)
    );
    db.commit(
        session,
        &[
            put(Collection::Progress, "folder-skip/v1/abc", b"skip"),
            put(Collection::Progress, "viewer-passage/v1/def", b"mark"),
            put(Collection::Progress, "progress/1/1/1", b"p1"),
            put(Collection::Queue, "selected", b"sel"),
            put(Collection::Queue, "download/1", b"dl"),
            put(Collection::Queue, "recent/a", b"ra"),
        ],
    )
    .unwrap();
    db.commit(
        session,
        &[put(Collection::Progress, "progress/1/2/1", b"p2")],
    )
    .unwrap();
    assert_eq!(db.count_prefix(Collection::Progress, "progress/"), Ok(2));
    assert_eq!(db.count_prefix(Collection::Queue, "recent/"), Ok(1));
    assert_eq!(db.count_prefix(Collection::Progress, "prog%"), Ok(0));
    drop(db);
    let mut reader = Database::open_read_only(&profile).unwrap();
    assert_eq!(reader.clear_progress(session), Err(DbError::ReadOnly));
    drop(reader);
    let mut db = Database::open_current(&profile).unwrap();
    assert_eq!(db.clear_progress(session), Ok(2));
    assert_eq!(db.count_prefix(Collection::Progress, "progress/"), Ok(0));
    assert_eq!(db.revision(), Ok(1));
    assert!(
        db.get(Collection::Progress, "folder-skip/v1/abc")
            .unwrap()
            .is_some()
    );
    assert!(
        db.get(Collection::Progress, "viewer-passage/v1/def")
            .unwrap()
            .is_some()
    );
    assert_eq!(db.clear_recent(session), Ok(1));
    assert_eq!(db.count_prefix(Collection::Queue, "recent/"), Ok(0));
    assert!(db.get(Collection::Queue, "selected").unwrap().is_some());
    assert!(db.get(Collection::Queue, "download/1").unwrap().is_some());
    assert_eq!(db.clear_progress(session), Ok(0));
    drop(db);
    let reopened = Database::open_current(&profile).unwrap();
    assert_eq!(reopened.revision(), Ok(1));
    assert_eq!(reopened.list(Collection::Progress, "").unwrap().len(), 2);
    assert_eq!(reopened.list(Collection::Queue, "").unwrap().len(), 2);
}

#[test]
fn prune_missing_and_favorites_are_exact_transactional_and_fail_closed() {
    let (_dir, profile) = setup();
    let session = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    db.commit(
        session,
        &[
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
        ],
    )
    .unwrap();
    assert_eq!(
        db.prune_missing(session, |t| t.contains("/missing/")),
        Ok(2)
    );
    assert_eq!(db.count_prefix(Collection::Queue, "recent/"), Ok(2));
    assert_eq!(db.count_prefix(Collection::Progress, "progress/"), Ok(1));
    assert!(
        db.get(Collection::Progress, "folder-skip/v1/abc")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        db.prune_missing(session, |t| t.contains("/missing/")),
        Ok(0)
    );
    assert_eq!(
        db.prune_missing(session.wrapping_add(1), |_| true),
        Err(DbError::Stale)
    );

    assert_eq!(db.set_favorite(session, "a.mkv", true), Ok(true));
    assert_eq!(db.set_favorite(session, "a.mkv", true), Ok(false));
    assert_eq!(db.set_favorite(session, "a.mkv2", true), Ok(true));
    assert_eq!(
        (db.is_favorite("a.mkv"), db.is_favorite("a.mkv2")),
        (Ok(true), Ok(true))
    );
    assert_eq!(db.list_favorites().unwrap(), vec!["a.mkv", "a.mkv2"]);
    assert_eq!(db.set_favorite(session, "a.mkv", false), Ok(true));
    assert_eq!(db.set_favorite(session, "a.mkv", false), Ok(false));
    assert_eq!(
        (db.is_favorite("a.mkv"), db.is_favorite("a.mkv2")),
        (Ok(false), Ok(true))
    );
    assert_eq!(
        db.set_favorite(session, "bad\nuri", true),
        Err(DbError::Invalid)
    );
    assert_eq!(
        db.set_favorite(session.wrapping_add(1), "x", true),
        Err(DbError::Stale)
    );
    drop(db);
    assert_eq!(
        Database::open_current(&profile)
            .unwrap()
            .list_favorites()
            .unwrap(),
        vec!["a.mkv2"]
    );
}

#[test]
fn recent_files_are_ordered_unique_bounded_and_carry_progress() {
    let (_dir, profile) = setup();
    let session = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    db.commit(
        session,
        &[put(Collection::Progress, "progress/1/2/3", b"p")],
    )
    .unwrap();
    db.touch_recent(session, "1/2/3", "/v/a.mkv", 100).unwrap();
    db.touch_recent(session, "1/4/5", "/v/b.mkv", 200).unwrap();
    db.touch_recent(session, "1/2/3", "/v/a.mkv", 50).unwrap();
    assert_eq!(
        db.recent().unwrap(),
        [
            ("/v/a.mkv".to_owned(), Some(b"p".to_vec())),
            ("/v/b.mkv".to_owned(), None)
        ]
    );
    db.touch_recent(session, "1/4/6", "/v/b.mkv", 300).unwrap();
    assert_eq!(db.count_prefix(Collection::Queue, "recent/"), Ok(2));
    for i in 0..30 {
        db.touch_recent(session, &format!("2/{i}/1"), &format!("/v/{i}"), 400 + i)
            .unwrap();
    }
    let recent = db.recent().unwrap();
    assert_eq!(
        (recent.len(), recent[0].0.as_str()),
        (RECENT_LIMIT, "/v/29")
    );
    assert_eq!(db.clear_recent(session), Ok(RECENT_LIMIT));
}

#[test]
fn touch_recent_uses_exact_media_segment_exact_key_delete_and_guards_u64_max() {
    let (_dir, profile) = setup();
    let session = profile.session_id();
    let mut db = Database::open(&profile).unwrap();
    db.touch_recent(session, "1/2/3", "/v/first.mkv", 100)
        .unwrap();
    let rev_before = db.revision().unwrap();
    db.touch_recent(session, "2/3", "/v/second.mkv", 200)
        .unwrap();
    assert_eq!(db.revision().unwrap(), rev_before + 1);
    assert_eq!(
        db.recent().unwrap(),
        [
            ("/v/second.mkv".to_owned(), None),
            ("/v/first.mkv".to_owned(), None)
        ]
    );
    db.commit(
        session,
        &[
            put(
                Collection::Queue,
                "recent/00000000000000000050/1/2",
                b"/v/p1.mkv",
            ),
            put(
                Collection::Queue,
                "recent/00000000000000000050/1/20",
                b"/v/p20.mkv",
            ),
        ],
    )
    .unwrap();
    db.touch_recent(session, "1/2", "/v/p1-new.mkv", 300)
        .unwrap();
    let paths: Vec<_> = db.recent().unwrap().into_iter().map(|(p, _)| p).collect();
    assert!(paths.iter().any(|p| p == "/v/p20.mkv") && paths.iter().any(|p| p == "/v/p1-new.mkv"));
    assert!(!paths.iter().any(|p| p == "/v/p1.mkv"));
    db.touch_recent(session, "9/9/9", "/v/max.mkv", u64::MAX)
        .unwrap();
    let rev_at_max = db.revision().unwrap();
    assert_eq!(
        db.touch_recent(session, "9/9/10", "/v/after-max.mkv", u64::MAX),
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
    let session = p.session_id();
    let mut db = Database::open(&p).unwrap();
    db.commit(
        session,
        &[
            put(Collection::Library, "\u{D7FF}a", b"1"),
            put(Collection::Library, "\u{E000}a", b"2"),
            put(Collection::Library, "\u{10FFFF}a", b"3"),
            put(Collection::Library, "\u{10FFFF}b", b"4"),
        ],
    )
    .unwrap();
    db.commit(session, &[put(Collection::Library, "top/keep", b"5")])
        .unwrap();
    assert_eq!(db.count_prefix(Collection::Library, "\u{D7FF}"), Ok(1));
    assert_eq!(db.count_prefix(Collection::Library, "\u{10FFFF}"), Ok(2));
    assert_eq!(
        db.delete_prefix(session, Collection::Library, "\u{D7FF}"),
        Ok(1)
    );
    assert_eq!(db.revision(), Ok(2));
    assert_eq!(db.count_prefix(Collection::Library, "\u{E000}"), Ok(1));
    assert_eq!(
        db.delete_prefix(session, Collection::Library, "\u{10FFFF}"),
        Ok(2)
    );
    assert_eq!(db.revision(), Ok(2));
    assert_eq!(
        db.delete_prefix(session, Collection::Library, "top/"),
        Ok(1)
    );
    assert_eq!(db.revision(), Ok(1));
    assert_eq!(schema::inspect(&db.conn, p.id()), Ok((schema::VERSION, 1)));
}
