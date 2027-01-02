use super::*;
use iris_base::{fs_util::FileStamp, text::hex_encode};
use iris_data::{Profile, ProfileMode};
use std::fs;

const PRIVATE: &str = "https://example.invalid/personal-marker";

fn setup(parent: &Path) -> Profile {
    let profile = Profile::create(parent, ProfileMode::Normal, false).unwrap();
    Database::open(&profile).unwrap();
    let old = parent.join("private-folder");
    fs::create_dir(&old).unwrap();
    for lock in [
        ".iris-instance.lock",
        ".iris-profile-restore.lock",
        "records.lock",
        "queue.lock",
    ] {
        fs::write(old.join(lock), []).unwrap();
    }
    fs::write(
        old.join("settings.conf"),
        "seek_step=2.5\ntelemetry_enabled=true\n",
    )
    .unwrap();
    let line = format!("{}\t1\t42.500\t120.000\n", hex_encode(PRIVATE.as_bytes()));
    fs::write(old.join("records.tsv"), line).unwrap();
    let queue = format!(
        r#"{{"version":1,"order":"sequential","items":[{{"uri":"{PRIVATE}","title":"private-title","kind":"video"}}]}}"#
    );
    fs::write(old.join("queue.json"), queue).unwrap();
    profile
}

#[test]
fn selected_previews_only_return_summaries_on_a_read_only_library() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let db = Database::open_read_only(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let old = parent.join("private-folder");
    let root = profile.root().unwrap();
    let stamp = || {
        [
            root.join("library.sqlite3"),
            old.join("settings.conf"),
            old.join("queue.json"),
            old.join("records.tsv"),
        ]
        .map(|path| FileStamp::read(&path).unwrap().unwrap())
    };
    let before = stamp();
    let revision = db.revision().unwrap();
    for (topic, zh, en) in [
        (Topic::Preferences, "另有 1 项不会迁入", "Omitted entries 1"),
        (Topic::Favorites, "1 · 非本地来源", "1 · Non-local source"),
        (Topic::Queue, "1 · 非本地来源", "1 · Non-local source"),
    ] {
        for (english, phrase) in [(false, zh), (true, en)] {
            let (text, action) =
                read(&db, owner, &old, topic, &CancelToken::new(), english).unwrap();
            assert!(action.is_none());
            assert!(text.contains(phrase), "{text}");
            assert!(!text.contains("Add folder") && !text.contains("“添加目录”"));
            for private in [
                "private-",
                "personal-marker",
                "telemetry",
                "seek_step",
                "confirm=",
                "example.invalid",
                &hex_encode(PRIVATE.as_bytes()),
            ] {
                assert!(!text.contains(private));
            }
        }
    }
    assert_eq!(db.revision().unwrap(), revision);
    assert_eq!(stamp(), before);
    assert_eq!(old.read_dir().unwrap().count(), 7);
    assert!(!root.join("works").exists());
    assert!(!root.join("settings.toml").exists());
}

#[test]
fn stale_owners_cancellation_and_unsafe_sources_stop_before_display() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let db = Database::open_current(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let old = parent.join("private-folder");
    let token = CancelToken::new();
    let run = |path: &Path| read(&db, owner, path, Topic::Queue, &token, false).map(drop);
    for path in [
        Path::new("private-folder"),
        &parent,
        profile.root().unwrap(),
    ] {
        assert_eq!(run(path), Err(Issue::Folder));
    }
    for stale in [(owner.0 ^ 1, owner.1), (owner.0, owner.1 ^ 1)] {
        assert_eq!(
            read(&db, stale, &old, Topic::Queue, &token, false).map(drop),
            Err(Issue::Changed)
        );
    }
    for guide in [
        Topic::Import,
        Topic::Recovery,
        Topic::Location,
        Topic::Backup,
    ] {
        assert_eq!(
            read(&db, owner, &old, guide, &token, false).map(drop),
            Err(Issue::Folder)
        );
    }
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(old.join("queue.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert_eq!(run(&old), Err(Issue::Busy));
    drop(lock);
    fs::write(old.join("queue.json"), b"{broken").unwrap();
    assert_eq!(run(&old), Err(Issue::Invalid));
    fs::write(old.join(".iris-profile-restore"), []).unwrap();
    assert_eq!(run(&old), Err(Issue::Unfinished));
    token.cancel();
    assert_eq!(run(&old), Err(Issue::Cancelled));
    assert_eq!(fs::read(old.join("queue.json")).unwrap(), b"{broken");
}

#[test]
fn long_lists_bound_the_visible_positions_and_explain_how_to_inspect_the_rest() {
    let report = Report {
        status: Status::Conflict,
        items: 21,
        source_bytes: 1000,
        unmatched: (1..=21)
            .map(|row| media::Unmatched {
                row,
                reason: UnmatchedReason::NotIndexed,
            })
            .collect(),
        offline: 0,
        duplicates: 0,
    };
    let text = media_summary(&report, Selection::Favorites, None, false);
    assert!(text.contains("未匹配 21 项"));
    assert!(text.contains("\n20 · 未登记"));
    assert!(!text.contains("\n21 · 未登记"));
    assert!(text.contains("--explain"));
    assert!(text.contains("添加目录"));
}

#[test]
fn reviewed_backup_then_repair_restores_only_the_absent_original_and_never_the_database() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let mut db = Database::open_current(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let old = parent.join("private-folder");
    let note = old.join("notes/notes.md");
    fs::create_dir(old.join("notes")).unwrap();
    fs::write(old.join("notes/notes.lock"), []).unwrap();
    fs::write(&note, PRIVATE).unwrap();
    let archive = parent.join("private-archive");
    fs::create_dir(&archive).unwrap();
    let token = CancelToken::new();
    let review = |db: &Database<'_>, topic| read(db, owner, &archive, topic, &token, false);
    let stale = review(&db, Topic::Archive).unwrap().1.unwrap();
    read(&db, owner, &note, Topic::Note, &token, false)
        .unwrap()
        .1
        .unwrap()
        .commit(owner, &mut db)
        .unwrap();
    assert_eq!(stale.commit(owner, &mut db), Err(Issue::Changed));
    assert!(archive.read_dir().unwrap().next().is_none());
    let (summary, cancel) = review(&db, Topic::Archive).unwrap();
    assert!(
        summary.contains("笔记 1 篇") && !summary.contains("private") && !summary.contains(PRIVATE)
    );
    assert_eq!(cancel.unwrap().label().0, "确认备份");
    assert!(archive.read_dir().unwrap().next().is_none());
    let live = profile.root().unwrap().join("library.sqlite3");
    let database = FileStamp::read(&live).unwrap();
    review(&db, Topic::Archive)
        .unwrap()
        .1
        .unwrap()
        .commit(owner, &mut db)
        .unwrap();
    assert_eq!(review(&db, Topic::Archive).err(), Some(Issue::Occupied));
    assert!(review(&db, Topic::RepairWorks).unwrap().1.is_none());
    let works = profile.works_dir().unwrap();
    let original = works.read_dir().unwrap().next().unwrap().unwrap().path();
    fs::rename(&original, parent.join("displaced")).unwrap();
    let (preview, action) = review(&db, Topic::RepairWorks).unwrap();
    assert!(preview.contains("需复制原件 1 个") && !preview.contains(PRIVATE));
    let action = action.unwrap();
    assert_eq!(action.label().1, "Recover originals");
    fs::write(&original, "local edit").unwrap();
    assert_eq!(action.commit(owner, &mut db), Err(Issue::Changed));
    assert_eq!(fs::read_to_string(&original).unwrap(), "local edit");
    fs::rename(&original, parent.join("held")).unwrap();
    review(&db, Topic::RepairWorks)
        .unwrap()
        .1
        .unwrap()
        .commit(owner, &mut db)
        .unwrap();
    assert_eq!(fs::read_to_string(&original).unwrap(), PRIVATE);
    assert_eq!(FileStamp::read(&live).unwrap(), database);
    assert!(review(&db, Topic::RepairWorks).unwrap().1.is_none());
}

#[test]
fn indexed_progress_and_recent_items_need_a_fresh_confirmation_and_never_launch_media() {
    use iris_data::library::{AuthorizedFile, LibraryIndex};
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let mut db = Database::open_current(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let old = parent.join("private-folder");
    let folder = parent.join("media");
    let path = folder.join("private #1.mkv");
    fs::create_dir(&folder).unwrap();
    fs::write(&path, b"movie").unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let file = AuthorizedFile {
        path: path.clone(),
        captured: None,
    };
    let scan = index.revision().scan(&folder, [Ok(file)]).unwrap();
    index.publish(&mut db, scan).unwrap();
    let uri = url::Url::from_file_path(&path).unwrap();
    let key = hex_encode(uri.as_str().as_bytes());
    let progress = old.join("records.tsv");
    let recent = old.join("recent.tsv");
    let record = format!("{key}\t1\t12.345\t120.000\twatched={}\n", "1".repeat(256));
    let last = format!("{key}\t{}\n", hex_encode(b"private title"));
    fs::write(&progress, &record).unwrap();
    fs::write(&recent, &last).unwrap();
    let review = |db: &Database<'_>, topic| {
        read(db, owner, &old, topic, &CancelToken::new(), false).unwrap()
    };
    let revision = db.revision().unwrap();
    let stale = review(&db, Topic::Progress).1.unwrap();
    fs::write(&progress, format!("{key}\t1\t50.000\t120.000\n")).unwrap();
    assert_eq!(stale.commit(owner, &mut db), Err(Issue::Changed));
    assert_eq!(db.revision(), Ok(revision));
    fs::write(&progress, &record).unwrap();
    let stale_recent = review(&db, Topic::Recent).1.unwrap();
    let (_, ready) = review(&db, Topic::Progress);
    ready.unwrap().commit(owner, &mut db).unwrap();
    assert!(review(&db, Topic::Progress).1.is_none());
    assert_eq!(stale_recent.commit(owner, &mut db), Err(Issue::Changed));
    let (summary, action) = review(&db, Topic::Recent);
    assert!(summary.contains(media::RECENT_LIST) && !summary.contains("private"));
    action.unwrap().commit(owner, &mut db).unwrap();
    assert!(review(&db, Topic::Recent).1.is_none());
    assert_eq!(db.revision(), Ok(revision + 2));
    assert!(db.recent().unwrap().is_empty());
    assert_eq!(fs::read_to_string(progress).unwrap(), record);
    assert_eq!(fs::read_to_string(&recent).unwrap(), last);

    // Local edits and a changed legacy title must both survive a reimport.
    use iris_data::playlist::PlaylistStore;
    let first_id = PlaylistStore::catalog(&db).unwrap()[0].version.id;
    let mut first = PlaylistStore::open(&db, first_id).unwrap().unwrap();
    first
        .edit(&mut db, |list| {
            list.rename(list.version(), "private version".into())
        })
        .unwrap();
    let other = format!("{key}\t{}\n", hex_encode(b"private new title"));
    fs::write(&recent, &other).unwrap();
    let before = db.revision().unwrap();
    let (summary, cancel) = review(&db, Topic::Recent);
    assert!(
        summary.contains("1 个位置有差异") && !summary.contains("private"),
        "{summary}"
    );
    assert_eq!(cancel.unwrap().label().0, "另存独立列表");
    assert!(summary.contains("当前列表已改名") && summary.contains("差异位置 1"));
    assert_eq!(db.revision(), Ok(before));
    let (summary, action) =
        read(&db, owner, &old, Topic::Recent, &CancelToken::new(), true).unwrap();
    assert!(summary.contains("1 differing position") && !summary.contains("private"));
    let action = action.unwrap();
    assert_eq!(action.label().1, "Import as separate playlist");
    fs::write(&recent, &last).unwrap();
    assert_eq!(action.commit(owner, &mut db), Err(Issue::Changed));
    fs::write(&recent, &other).unwrap();
    review(&db, Topic::Recent)
        .1
        .unwrap()
        .commit(owner, &mut db)
        .unwrap();
    assert!(review(&db, Topic::Recent).1.is_none());
    assert_eq!(db.revision(), Ok(before + 1));
    let catalog = PlaylistStore::catalog(&db).unwrap();
    assert_eq!(catalog.len(), 2);
    let titles = catalog
        .iter()
        .map(|row| {
            let current = PlaylistStore::open(&db, row.version.id).unwrap().unwrap();
            current.list().rows()[0].track.title.clone().unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(titles, ["private title", "private new title"]);
    assert_eq!(catalog[0].name, "private version");
    assert!(db.recent().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&recent).unwrap(), other);
}

#[test]
fn note_selection_never_exposes_text_and_requires_confirmation_for_each_separate_copy() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let mut db = Database::open_current(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let old = parent.join("private-folder");
    let dir = old.join("notes");
    let path = dir.join("notes.md");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("notes.lock"), []).unwrap();
    let text = format!(
        "{PRIVATE}\n![private-title](attachment:{})\n",
        "a".repeat(64)
    );
    fs::write(&path, &text).unwrap();
    let token = CancelToken::new();
    let preview = |db: &Database<'_>| read(db, owner, &path, Topic::Note, &token, false).unwrap();
    for invalid in [
        old.join("notes.md"),
        dir.join("notes.txt"),
        path.with_extension("md.old"),
    ] {
        assert_eq!(
            read(&db, owner, &invalid, Topic::Note, &token, false).err(),
            Some(Issue::Note)
        );
    }
    let (summary, cancel) = preview(&db);
    assert!(summary.contains("帧图缺失 1 张"));
    assert!(!summary.contains("private") && !summary.contains(PRIVATE));
    assert_eq!(cancel.unwrap().label().0, "确认导入");
    assert_eq!(db.revision(), Ok(0));
    assert!(!profile.root().unwrap().join("works").exists());
    let stale = preview(&db).1.unwrap();
    assert_eq!(
        stale.commit((owner.0, owner.1 ^ 1), &mut db),
        Err(Issue::Changed)
    );
    assert_eq!(db.revision(), Ok(0));
    preview(&db).1.unwrap().commit(owner, &mut db).unwrap();
    let id = db.search_notes("").unwrap().matches[0];
    assert_eq!(db.note(id).unwrap().markdown(), text);
    assert!(preview(&db).1.is_none());
    fs::write(&path, "private replacement").unwrap();
    let (summary, action) = preview(&db);
    assert!(summary.contains("另存副本") && !summary.contains("private"));
    let action = action.unwrap();
    assert_eq!(action.label().1, "Import as copy");
    fs::write(&path, "final source").unwrap();
    assert_eq!(action.commit(owner, &mut db), Err(Issue::Changed));
    assert_eq!(db.revision(), Ok(1));
    preview(&db).1.unwrap().commit(owner, &mut db).unwrap();
    assert_eq!(db.note(id).unwrap().markdown(), text);
    let copy_id = db.search_notes("final source").unwrap().matches[0];
    assert_eq!(db.note(copy_id).unwrap().conflict_of(), Some(id));
    assert!(preview(&db).1.is_none());
    assert_eq!(db.revision(), Ok(2));
    assert_eq!(fs::read_to_string(path).unwrap(), "final source");
}

#[test]
fn archive_review_and_commit_run_off_writer_and_report_damaged_unindexed_originals() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let mut db = Database::open_current(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let mut draft =
        iris_data::annotations::Draft::new(&db, iris_plugin_host::highlights::NoteTarget::General)
            .unwrap();
    draft.markdown = "healthy body".into();
    draft.save(&mut db).unwrap();
    // Place an unindexed damaged work file in works/ (simulating retired damaged note).
    let damaged_name = format!("{}-{}.md", "ab".repeat(16), "cd".repeat(32));
    fs::write(profile.works_dir().unwrap().join(&damaged_name), "tampered").unwrap();

    let archive = parent.join("archive-out");
    fs::create_dir(&archive).unwrap();

    // Cancelled token aborts snapshot_archive immediately.
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(
        snapshot_archive(&db, owner, &archive, &cancelled).err(),
        Some(Issue::Cancelled)
    );

    // Off-writer two-stage review + commit succeeds and surfaces damaged_originals.
    let token = CancelToken::new();
    let (snap, folder) = snapshot_archive(&db, owner, &archive, &token).unwrap();
    let plan = snap.prepare(&token).unwrap();
    let (summary, op) =
        finish_archive_review(&db, owner, &archive, &folder, plan, &token, true).unwrap();
    assert!(
        summary.contains("Excluded 1 damaged unindexed original(s)"),
        "{summary}"
    );
    let Operation::Archive(mut plan) = op.unwrap() else {
        panic!("expected Archive operation");
    };
    verify_archive_live(&db, owner, &plan).unwrap();
    plan.stage_files(&token).unwrap();
    publish_archive(&db, owner, *plan).unwrap();
    assert!(archive.join("library.sqlite3").exists());
    assert!(!archive.join("works").join(&damaged_name).exists());

    // Dropping Intent::ApplyingMaintenance (window teardown -> `self.palette = None`)
    // cancels the off-writer staging token immediately so `stage_files` aborts.
    let archive2 = parent.join("archive-cancel");
    fs::create_dir(&archive2).unwrap();
    let cancel = CancelToken::new();
    let (snap2, _) = snapshot_archive(&db, owner, &archive2, &cancel).unwrap();
    let mut plan2 = snap2.prepare(&cancel).unwrap();
    let intent = super::super::Intent::ApplyingMaintenance {
        ticket: std::rc::Rc::new(()),
        _cancel: Some(super::super::Transfer(cancel.clone())),
    };
    assert!(!cancel.is_cancelled());
    drop(intent);
    assert!(cancel.is_cancelled());
    assert_eq!(
        plan2.stage_files(&cancel),
        Err(iris_data::db::DbError::Stale)
    );
    assert!(!archive2.join("library.sqlite3").exists());
}

#[test]
fn damaged_note_blocks_archive_offers_retire_operation_and_fails_closed_on_read_only_or_bad_works()
{
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let mut db = Database::open_current(&profile).unwrap();

    let mut healthy =
        iris_data::annotations::Draft::new(&db, iris_plugin_host::highlights::NoteTarget::General)
            .unwrap();
    healthy.markdown = "keep healthy".into();
    let healthy_id = healthy.save(&mut db).unwrap().id();

    let mut doomed =
        iris_data::annotations::Draft::new(&db, iris_plugin_host::highlights::NoteTarget::General)
            .unwrap();
    doomed.markdown = "will be tampered".into();
    let doomed_id = doomed.save(&mut db).unwrap().id();

    let works = profile.works_dir().unwrap();
    let doomed_md = fs::read_dir(&works)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("md")
                && fs::read_to_string(path).ok().as_deref() == Some("will be tampered")
        })
        .unwrap();
    let _ = doomed_id;
    fs::write(&doomed_md, b"externally ruined").unwrap();

    let archive = parent.join("archive-blocked");
    fs::create_dir(&archive).unwrap();
    let token = CancelToken::new();

    // Read-only database fails closed instead of offering retirement.
    drop(db);
    {
        let ro = Database::open_read_only(&profile).unwrap();
        let ro_owner = (ro.profile_id(), ro.session_id());
        assert_eq!(
            review_damaged_notes_for_archive(&ro, ro_owner, &token, true).err(),
            Some(Issue::Archive)
        );
    }

    let mut db = Database::open_current(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());

    // Writable Topic::Archive review catches DbError::Corrupt and offers RetireDamagedNotes.
    let (summary, op) = read(&db, owner, &archive, Topic::Archive, &token, true).unwrap();
    assert!(summary.contains("Found 1 damaged"), "{summary}");
    let op = op.unwrap();
    assert!(matches!(op, Operation::RetireDamagedNotes));
    assert_eq!(op.label().1, "Retire damaged note records");

    // Committing RetireDamagedNotes removes only the damaged record, keeps the
    // disk file and healthy note intact, and unblocks subsequent backup.
    op.commit(owner, &mut db).unwrap();
    assert_eq!(db.note(healthy_id).unwrap().markdown(), "keep healthy");
    assert_eq!(fs::read(&doomed_md).unwrap(), b"externally ruined");
    let (ok_summary, ok_op) = read(&db, owner, &archive, Topic::Archive, &token, true).unwrap();
    assert!(
        ok_summary.contains("Excluded 1 damaged unindexed original(s)"),
        "{ok_summary}"
    );
    assert!(matches!(ok_op, Some(Operation::Archive(_))));

    // Tampered works/ directory (symlink) fails closed on review_damaged_notes_for_archive.
    #[cfg(unix)]
    {
        let decoy = parent.join("decoy-works");
        fs::create_dir(&decoy).unwrap();
        let moved = parent.join("moved-works");
        fs::rename(&works, &moved).unwrap();
        std::os::unix::fs::symlink(&decoy, &works).unwrap();
        assert_eq!(
            review_damaged_notes_for_archive(&db, owner, &token, true).err(),
            Some(Issue::Archive)
        );
        fs::remove_file(&works).unwrap();
        fs::rename(&moved, &works).unwrap();
    }
}
