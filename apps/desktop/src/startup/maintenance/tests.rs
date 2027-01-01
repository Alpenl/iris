use super::*;
use iris_base::fs_util::FileStamp;
use iris_data::{
    library::{AuthorizedFile, LibraryIndex},
    playlist::PlaylistStore,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

mod preferences;

const BODY: &str = "# 合成笔记\r\n不显示于维护输出\r\n";

fn initialize(parent: &Path) -> PathBuf {
    let profile = Profile::create(parent, ProfileMode::Normal, false).unwrap();
    Database::open(&profile).unwrap();
    profile.root().unwrap().to_owned()
}

fn reopen(parent: &Path) -> Profile {
    Profile::reopen(parent, ProfileMode::Normal, false).unwrap()
}

fn legacy(parent: &Path) -> PathBuf {
    let source = parent.join("legacy");
    fs::create_dir_all(source.join("notes")).unwrap();
    for file in [
        ".iris-instance.lock",
        ".iris-profile-restore.lock",
        "notes/notes.lock",
    ] {
        fs::write(source.join(file), []).unwrap();
    }
    fs::write(source.join("notes/notes.md"), BODY).unwrap();
    fs::write(
        source.join("settings.conf"),
        "seek_step=2.5\ntelemetry_enabled=true\n",
    )
    .unwrap();
    source
}

fn operation(
    parent: &Path,
    flag: &str,
    directory: &Path,
    answer: impl FnOnce(&str, &str) -> Result<bool>,
) -> Result<Option<String>> {
    let mut args = vec![
        "--profile-dir".into(),
        parent.into(),
        flag.into(),
        directory.into(),
    ];
    if flag == "--import-note" {
        args.push("notes".into());
    }
    session(command::parse(&args).unwrap().unwrap(), answer)
}

fn approve(details: &str, code: &str) -> Result<bool> {
    assert!(!details.contains("合成笔记"));
    assert_eq!(code.len(), 64);
    command::confirmed(format!("confirm {code}\n").as_bytes(), code)
}

fn unexpected(_: &str, _: &str) -> Result<bool> {
    panic!("an unsafe request reached confirmation")
}

fn explain(parent: &Path, flag: &str, directory: &Path) -> Result<String> {
    let args = [
        "--profile-dir".into(),
        parent.into(),
        flag.into(),
        directory.into(),
        "--explain".into(),
    ];
    let request = command::parse(&args).unwrap().unwrap();
    session(request, unexpected)?.ok_or("inspection cannot issue a confirmation")
}

#[test]
fn a_picker_selection_obeys_the_offline_absolute_directory_contract() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let old = legacy(&parent);
    assert_eq!(selected_folder(&old).as_deref(), Some(old.as_path()));
    // PathBuf::push normalizes ".." on verbatim Windows paths. Preserve
    // the exact spelling handed to the application by a picker or shell.
    let mut traversed = old.as_os_str().to_owned();
    for component in ["..", "legacy"] {
        traversed.push(std::path::MAIN_SEPARATOR_STR);
        traversed.push(component);
    }
    for path in [
        PathBuf::from("legacy"),
        PathBuf::from(traversed),
        old.join("missing"),
        old.join("settings.conf"),
    ] {
        assert_eq!(selected_folder(&path), None);
    }
    #[cfg(unix)]
    {
        let alias = parent.join("alias");
        std::os::unix::fs::symlink(&old, &alias).unwrap();
        assert_eq!(selected_folder(&alias), None);
    }
}

#[test]
fn an_active_desktop_lease_blocks_restore_repair_and_import_before_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let old = legacy(&parent);
    let root = initialize(&parent);
    let backup = parent.join("backup");
    fs::create_dir(&backup).unwrap();
    operation(&parent, "--backup-profile", &backup, approve)
        .unwrap()
        .unwrap();
    let active = reopen(&parent);
    let db = Database::open_current(&active).unwrap();
    let revision = db.revision().unwrap();
    let library = root.join("library.sqlite3");
    let stamp = FileStamp::read(&library).unwrap();
    for (flag, directory) in [
        ("--restore-profile", &backup),
        ("--repair-profile", &backup),
        ("--backup-preferences", &backup),
        ("--restore-preferences", &backup),
        ("--import-preferences", &old),
        ("--import-note", &old),
    ] {
        assert_eq!(operation(&parent, flag, directory, unexpected), Err(BUSY));
    }
    assert_eq!(db.revision().unwrap(), revision);
    assert_eq!(FileStamp::read(&library).unwrap(), stamp);
    assert!(!root.join("settings.toml").exists());
    assert!(!root.join("works").exists());
}

#[test]
fn no_implicit_profile_and_no_replaying_a_previous_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let out = parent.join("archive");
    fs::create_dir(&out).unwrap();
    assert!(operation(&parent, "--backup-profile", &out, unexpected).is_err());
    assert!(!parent.join("iris-next").exists());
    let root = initialize(&parent);
    let db = root.join("library.sqlite3");
    let original = FileStamp::read(&db).unwrap().unwrap();
    let mut prior = String::new();
    let cancelled = operation(&parent, "--backup-profile", &out, |details, code| {
        assert!(details.contains("notes=0 drafts=0"));
        assert!(details.contains(&format!("source_bytes={} files=0", original.len())));
        prior = code.to_owned();
        assert_eq!(
            operation(&parent, "--backup-profile", &out, unexpected),
            Err(BUSY)
        );
        command::confirmed(&b"cancel\n"[..], code)
    });
    assert_eq!(cancelled, Ok(None));
    let replay = operation(&parent, "--backup-profile", &out, |_, code| {
        assert_ne!(code, prior);
        command::confirmed(format!("confirm {prior}\n").as_bytes(), code)
    });
    assert!(replay.unwrap_err().contains("confirmation"));
    assert!(operation(&parent, "--backup-profile", &root, unexpected).is_err());
    assert!(operation(&parent, "--backup-profile", &parent, unexpected).is_err());
    assert_eq!(FileStamp::read(&db).unwrap(), Some(original));
    assert!(!root.join("works").exists());
    assert_eq!(out.read_dir().unwrap().count(), 0);
}

#[test]
fn stale_and_conflicting_preferences_leave_both_sides_intact() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = initialize(&parent);
    let old = legacy(&parent);
    let input = old.join("settings.conf");
    let target = root.join("settings.toml");
    let stale = operation(&parent, "--import-preferences", &old, |details, code| {
        assert!(details.contains("status=ready"));
        assert!(details.contains("omitted=1"));
        assert!(!details.contains("telemetry"));
        let saved = parent.join("original");
        fs::rename(&input, &saved).unwrap();
        fs::copy(saved, &input).unwrap();
        approve(details, code)
    });
    assert_eq!(stale, Err(CHANGED));
    assert!(!target.exists());
    let stamp = FileStamp::read(&input).unwrap();
    let preferences = || {
        operation(&parent, "--import-preferences", &old, approve)
            .unwrap()
            .unwrap()
    };
    assert_eq!(preferences(), "outcome=imported");
    let written = FileStamp::read(&target).unwrap().unwrap();
    assert_eq!(preferences(), "outcome=already-matches");
    assert_eq!(FileStamp::read(&input).unwrap(), stamp);
    assert!(!fs::read_to_string(&target).unwrap().contains("telemetry"));
    fs::write(&input, "seek_step=9\n").unwrap();
    assert_eq!(
        operation(&parent, "--import-preferences", &old, unexpected),
        Err(CONFLICT)
    );
    assert_eq!(FileStamp::read(&target).unwrap(), Some(written));
    assert_eq!(fs::read_to_string(input).unwrap(), "seek_step=9\n");
}

fn legacy_media(parent: &Path) -> (PathBuf, PathBuf) {
    let old = legacy(parent);
    let dir = parent.join("selected");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("clip #1.mkv");
    fs::write(&path, b"sample").unwrap();
    let uri = url::Url::from_file_path(&path).unwrap();
    let records = format!(
        "{}\t1\t42.500\t120.000\n",
        hex_encode(uri.as_str().as_bytes())
    );
    let queue = serde_json::json!({
        "version": 1,
        "order": "sequential",
        "items": [
            {"uri": uri.as_str(), "title": "Clip A", "kind": "video"},
            {"uri": uri.as_str(), "title": "Clip B", "kind": "video"}
        ]
    });
    fs::write(old.join("records.lock"), []).unwrap();
    fs::write(old.join("queue.lock"), []).unwrap();
    let recent = format!("{}\t436c69702041\n", hex_encode(uri.as_str().as_bytes()));
    fs::write(old.join("recent.tsv"), recent).unwrap();
    fs::write(old.join("records.tsv"), records).unwrap();
    fs::write(old.join("queue.json"), queue.to_string()).unwrap();
    (old, path)
}

fn register_sample(parent: &Path, path: &Path) {
    let profile = reopen(parent);
    let mut db = Database::open_current(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let file = AuthorizedFile {
        path: path.to_owned(),
        captured: None,
    };
    let scan = index
        .revision()
        .scan(path.parent().unwrap(), [Ok(file)])
        .unwrap();
    index.publish(&mut db, scan).unwrap();
}

#[test]
fn imports_only_use_registered_media_and_preserve_each_queue_row_after_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = initialize(&parent);
    let (old, path) = legacy_media(&parent);
    let actions = [
        ("--import-favorites", "records.tsv", 1, 0),
        ("--import-progress", "records.tsv", 1, 0),
        ("--import-recent", "recent.tsv", 1, 0),
        ("--import-queue", "queue.json", 2, 1),
    ];
    let database = root.join("library.sqlite3");
    let empty = FileStamp::read(&database).unwrap();
    for (flag, name, items, duplicates) in actions {
        let bytes = fs::metadata(old.join(name)).unwrap().len();
        let mut expected = format!(
            "status=conflict source_bytes={bytes} items={items} unmatched={items} offline=0 duplicates={duplicates}"
        );
        for row in 1..=items {
            expected.push_str(&format!(
                "\niris-next: unmatched row={row} reason=not-indexed next=gallery-add-folder"
            ));
        }
        assert_eq!(explain(&parent, flag, &old).unwrap(), expected);
        assert_eq!(
            operation(&parent, flag, &old, unexpected),
            Err(media::UNMATCHED)
        );
    }
    assert_eq!(FileStamp::read(&database).unwrap(), empty);
    register_sample(&parent, &path);
    for (flag, name, items, duplicates) in actions {
        let selected = old.join(name);
        let bytes = fs::metadata(&selected).unwrap().len();
        let expected = format!(
            "status=ready source_bytes={bytes} items={items} unmatched=0 offline=0 duplicates={duplicates}"
        );
        let before = FileStamp::read(&database).unwrap();
        let untouched = fs::read(&database).unwrap();
        assert_eq!(explain(&parent, flag, &old).unwrap(), expected);
        assert_eq!(
            operation(&parent, flag, &old, |details, _| {
                assert_eq!(details, expected);
                Ok(false)
            }),
            Ok(None)
        );
        let stale = operation(&parent, flag, &old, |details, code| {
            let saved = parent.join(flag);
            fs::rename(&selected, &saved).unwrap();
            fs::copy(saved, &selected).unwrap();
            approve(details, code)
        });
        assert_eq!(stale, Err(CHANGED));
        assert_eq!(FileStamp::read(&database).unwrap(), before);
        assert!(fs::read(&database).unwrap() == untouched);
        let stamp = FileStamp::read(&selected).unwrap();
        assert_eq!(
            operation(&parent, flag, &old, approve).unwrap().as_deref(),
            Some("outcome=imported")
        );
        let after = FileStamp::read(&database).unwrap();
        let written = fs::read(&database).unwrap();
        assert!(written != untouched);
        assert_eq!(
            explain(&parent, flag, &old).unwrap(),
            expected.replace("status=ready", "status=already-matches")
        );
        assert_eq!(
            operation(&parent, flag, &old, approve).unwrap().as_deref(),
            Some("outcome=already-matches")
        );
        assert_eq!(FileStamp::read(&database).unwrap(), after);
        assert!(fs::read(&database).unwrap() == written);
        assert_eq!(FileStamp::read(&selected).unwrap(), stamp);
    }
    let profile = reopen(&parent);
    let db = Database::open_read_only(&profile).unwrap();
    let index = LibraryIndex::open(&db).unwrap();
    let mut entries = index.view().entries();
    let entry = entries.next().unwrap();
    assert!(entry.favorite && entries.next().is_none());
    let catalog = PlaylistStore::catalog(&db).unwrap();
    assert_eq!(catalog.len(), 2);
    let recent = catalog
        .iter()
        .find(|s| s.name == "Iris 0.0.67 · 最近打开")
        .unwrap();
    assert_eq!(recent.rows, 1);
    assert!(db.recent().unwrap().is_empty());
    let progress = db
        .get(
            iris_data::db::Collection::Progress,
            &iris_app::resume::progress_key(entry.key),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        iris_app::resume::saved(&progress.value)
            .unwrap()
            .position
            .as_millis(),
        42_500
    );
    let queue = catalog.iter().find(|s| s.name == "Iris 0.0.67").unwrap();
    let list = PlaylistStore::open(&db, queue.version.id).unwrap().unwrap();
    let rows = list.list().rows();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].id, rows[1].id);
    assert!(rows.iter().all(|row| row.track.media == entry.key));
    assert_eq!(rows[0].track.title.as_deref(), Some("Clip A"));
    assert_eq!(rows[1].track.title.as_deref(), Some("Clip B"));
    assert!(list.checkpoint().is_none());
    assert!(!root.join("works").exists() && !root.join("settings.toml").exists());
    assert_eq!(fs::read(path).unwrap(), b"sample");
}

#[test]
fn registering_a_missing_item_requires_new_review_in_the_reopened_profile() {
    use iris_data::import::media::{Selection::Favorites, inspect, preview};
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    initialize(&parent);
    let (old, path) = legacy_media(&parent);
    let mut blocked = {
        let profile = reopen(&parent);
        let db = Database::open_current(&profile).unwrap();
        let preview = preview(&old, &db, Favorites).unwrap();
        assert_eq!(preview.status(), Status::Conflict);
        assert_eq!(preview.unmatched(), 1);
        preview
    };
    register_sample(&parent, &path);
    {
        let profile = reopen(&parent);
        let db = Database::open_read_only(&profile).unwrap();
        assert_eq!(inspect(&old, &db, Favorites).unwrap().status, Status::Ready);
        assert_eq!(
            preview(&old, &db, Favorites).err(),
            Some(ImportError::Database(DbError::ReadOnly))
        );
    }
    {
        let profile = reopen(&parent);
        let mut db = Database::open_current(&profile).unwrap();
        let before = db.revision().unwrap();
        assert_eq!(blocked.confirm(&mut db), Err(ImportError::TargetChanged));
        assert_eq!(blocked.confirm(&mut db), Err(ImportError::Expired));
        assert_eq!(db.revision().unwrap(), before);
        let index = LibraryIndex::open(&db).unwrap();
        assert!(!index.view().entries().next().unwrap().favorite);
    }
    let imported = operation(&parent, "--import-favorites", &old, approve).unwrap();
    assert_eq!(imported.as_deref(), Some("outcome=imported"));
}

#[test]
fn media_explanation_keeps_physical_line_numbers_and_never_selects_the_newest_cut() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = initialize(&parent);
    let (old, path) = legacy_media(&parent);
    register_sample(&parent, &path);
    fs::write(&path, b"a new cut").unwrap();
    register_sample(&parent, &path);
    let file = old.join("records.tsv");
    let repeated = fs::read_to_string(&file).unwrap();
    let row = |uri: &str, favorite: u8| {
        format!("{}\t{favorite}\t1.000\t2.000\n", hex_encode(uri.as_bytes()))
    };
    let data = row("file:///skipped", 0)
        + &repeated
        + &row("https://example.invalid/private", 1)
        + &row("file:///bad%ZZ", 1);
    fs::write(&file, &data).unwrap();
    let database = root.join("library.sqlite3");
    let before = fs::read(&database).unwrap();
    let expected = format!(
        "status=conflict source_bytes={} items=3 unmatched=3 offline=0 duplicates=0\n\
         iris-next: unmatched row=2 reason=ambiguous next=review-library\n\
         iris-next: unmatched row=3 reason=non-local next=keep-original\n\
         iris-next: unmatched row=4 reason=unsupported next=keep-original",
        data.len(),
    );
    assert_eq!(explain(&parent, "--import-favorites", &old), Ok(expected));
    assert_eq!(
        operation(&parent, "--import-favorites", &old, unexpected),
        Err(media::UNMATCHED)
    );
    let guard = fs::File::options()
        .read(true)
        .write(true)
        .open(old.join("records.lock"))
        .unwrap();
    guard.try_lock().unwrap();
    assert_eq!(explain(&parent, "--import-favorites", &old), Err(BUSY));
    assert!(fs::read(database).unwrap() == before);
    assert_eq!(fs::read_to_string(file).unwrap(), data);
}

#[test]
fn inspection_and_retries_preserve_disconnected_media_without_opening_it() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    initialize(&parent);
    let (old, path) = legacy_media(&parent);
    register_sample(&parent, &path);
    let key = {
        let profile = reopen(&parent);
        let mut db = Database::open_current(&profile).unwrap();
        let mut index = LibraryIndex::open(&db).unwrap();
        let key = index.view().entries().next().unwrap().key;
        index
            .disconnect(&mut db, index.revision(), path.parent().unwrap())
            .unwrap();
        key
    };
    fs::rename(&path, parent.join("held-media")).unwrap();
    let flag = "--import-queue";
    let bytes = fs::metadata(old.join("queue.json")).unwrap().len();
    let expected =
        format!("status=ready source_bytes={bytes} items=2 unmatched=0 offline=2 duplicates=1");
    assert_eq!(explain(&parent, flag, &old).unwrap(), expected);
    assert_eq!(
        operation(&parent, flag, &old, |details, _| {
            assert_eq!(details, expected);
            Ok(false)
        }),
        Ok(None)
    );
    assert_eq!(
        operation(&parent, flag, &old, approve).unwrap().as_deref(),
        Some("outcome=imported")
    );
    assert_eq!(
        explain(&parent, flag, &old).unwrap(),
        expected.replace("status=ready", "status=already-matches")
    );
    assert_eq!(
        operation(&parent, flag, &old, approve).unwrap().as_deref(),
        Some("outcome=already-matches")
    );
    let profile = reopen(&parent);
    let db = Database::open_read_only(&profile).unwrap();
    assert!(!LibraryIndex::entry(&db, key).unwrap().available);
    let catalog = PlaylistStore::catalog(&db).unwrap();
    assert_eq!(catalog.len(), 1);
    let store = PlaylistStore::open(&db, catalog[0].version.id)
        .unwrap()
        .unwrap();
    let rows = store.list().rows();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.track.media == key));
    assert!(!path.exists());
}

#[test]
fn an_existing_playlist_name_is_not_permission_to_replace_it() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = initialize(&parent);
    let (old, path) = legacy_media(&parent);
    register_sample(&parent, &path);
    let version = {
        let profile = reopen(&parent);
        let mut db = Database::open_current(&profile).unwrap();
        PlaylistStore::create(&mut db, "Iris 0.0.67".into(), vec![])
            .unwrap()
            .list()
            .version()
    };
    let database = root.join("library.sqlite3");
    let before = FileStamp::read(&database).unwrap();
    let bytes = fs::metadata(old.join("queue.json")).unwrap().len();
    assert_eq!(
        explain(&parent, "--import-queue", &old).unwrap(),
        format!("status=conflict source_bytes={bytes} items=2 unmatched=0 offline=0 duplicates=1")
    );
    assert_eq!(
        operation(&parent, "--import-queue", &old, unexpected),
        Err(CONFLICT)
    );
    assert_eq!(FileStamp::read(&database).unwrap(), before);
    let profile = reopen(&parent);
    let db = Database::open_read_only(&profile).unwrap();
    let catalog = PlaylistStore::catalog(&db).unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].version, version);
    assert_eq!(catalog[0].rows, 0);
}

#[test]
fn notes_survive_broken_legacy_settings_then_repair_and_absent_only_restore() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = initialize(&parent);
    let old = legacy(&parent);
    let input = old.join("notes/notes.md");
    let original = FileStamp::read(&input).unwrap().unwrap();
    fs::write(old.join("settings.conf"), b"seek_step=?\n").unwrap();
    assert!(operation(&parent, "--import-preferences", &old, unexpected).is_err());
    let notes = || {
        operation(&parent, "--import-note", &old, approve)
            .unwrap()
            .unwrap()
    };
    assert_eq!(notes(), "outcome=imported");
    assert_eq!(notes(), "outcome=already-matches");
    assert!(!root.join("settings.toml").exists());
    let out = parent.join("archive");
    fs::create_dir(&out).unwrap();
    let works = root.join("works");
    let text = works.read_dir().unwrap().next().unwrap().unwrap().path();
    let displaced = parent.join("held.md");
    let replaced = operation(&parent, "--backup-profile", &out, |details, code| {
        assert!(details.contains("notes=1 drafts=0"));
        fs::rename(&text, &displaced).unwrap();
        fs::copy(&displaced, &text).unwrap();
        approve(details, code)
    });
    assert_eq!(replaced, Err(CHANGED));
    assert_eq!(out.read_dir().unwrap().count(), 0);
    #[cfg(unix)]
    {
        let leftovers = out.join("works");
        fs::create_dir(&leftovers).unwrap();
        let stale = operation(&parent, "--backup-profile", &out, |details, code| {
            fs::rename(&leftovers, parent.join("displaced-empty")).unwrap();
            fs::create_dir(&leftovers).unwrap();
            approve(details, code)
        });
        assert_eq!(stale, Err(CHANGED));
        assert_eq!(leftovers.read_dir().unwrap().count(), 0);
    }
    let completed = operation(&parent, "--backup-profile", &out, approve)
        .unwrap()
        .unwrap();
    assert!(completed.contains("notes=1 drafts=0 missing_frames=0"));
    assert_eq!(
        operation(&parent, "--backup-profile", &out, unexpected),
        Err(CONFLICT)
    );
    assert_eq!(
        operation(&parent, "--restore-profile", &out, unexpected),
        Err(CONFLICT)
    );
    fs::rename(&text, parent.join("missing.md")).unwrap();
    let repaired = operation(&parent, "--repair-profile", &out, approve)
        .unwrap()
        .unwrap();
    assert!(repaired.contains("to_copy=1"));
    assert_eq!(fs::read_to_string(&text).unwrap(), BODY);
    let database = root.join("library.sqlite3");
    fs::rename(&database, parent.join("held.sqlite3")).unwrap();
    fs::rename(&works, parent.join("held-works")).unwrap();
    let cancel = operation(&parent, "--restore-profile", &out, |_, code| {
        command::confirmed(&b""[..], code)
    });
    assert_eq!(cancel, Ok(None));
    assert!(!database.exists() && !works.exists());
    let restored = operation(&parent, "--restore-profile", &out, approve)
        .unwrap()
        .unwrap();
    assert!(restored.contains("to_copy=1"));
    assert_eq!(FileStamp::read(&input).unwrap(), Some(original));
    assert_eq!(fs::read_to_string(&input).unwrap(), BODY);
    assert_eq!(fs::read_to_string(&text).unwrap(), BODY);
    let profile = reopen(&parent);
    let db = Database::open_read_only(&profile).unwrap();
    assert_eq!(db.search_notes("合成笔记").unwrap().matches.len(), 1);
}

#[cfg(unix)]
#[test]
fn replacing_the_reviewed_destination_or_linking_its_parent_cannot_redirect_writes() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    initialize(&parent);
    let out = parent.join("chosen").join("archive");
    fs::create_dir_all(&out).unwrap();
    let saved = parent.join("moved");
    let stale = operation(&parent, "--backup-profile", &out, |details, code| {
        fs::rename(&out, &saved).unwrap();
        fs::create_dir(&out).unwrap();
        approve(details, code)
    });
    assert_eq!(stale, Err(CHANGED));
    let link = parent.join("alias");
    std::os::unix::fs::symlink(out.parent().unwrap(), &link).unwrap();
    assert!(
        operation(
            &parent,
            "--backup-profile",
            &link.join("archive"),
            unexpected
        )
        .is_err()
    );
    assert_eq!(out.read_dir().unwrap().count(), 0);
    assert_eq!(saved.read_dir().unwrap().count(), 0);
}
