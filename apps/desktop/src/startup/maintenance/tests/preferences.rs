use super::*;
use iris_data::config::Config;

const BACKUP: &str = "--backup-preferences";
const RESTORE: &str = "--restore-preferences";
const FILE: &str = "preferences.backup.json";
const SOURCE: &str =
    "seek_step=2.5\r\nresume_playback=false\r\n[future]\r\nopaque='unshared marker'\r\n";

fn folders() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = initialize(&parent);
    let copy = parent.join("prefs #1");
    fs::create_dir(&copy).unwrap();
    (temp, parent, root, copy)
}

fn save(parent: &Path, folder: &Path) {
    assert_eq!(
        operation(parent, BACKUP, folder, approve)
            .unwrap()
            .as_deref(),
        Some("outcome=backed-up"),
    );
}

#[test]
fn separate_copies_reuse_v1_round_trip_only_supported_fields_and_never_rewrite() {
    let (_temp, parent, root, folder) = folders();
    let (settings, saved) = (root.join("settings.toml"), folder.join(FILE));
    let untouched = [
        root.join("library.sqlite3"),
        root.join("profile.id"),
        root.join("update-policy"),
        root.join("window-layout.json"),
    ];
    fs::write(&untouched[2], b"disabled").unwrap();
    fs::write(&untouched[3], b"unshared marker").unwrap();
    let stamps = || {
        untouched
            .each_ref()
            .map(|path| FileStamp::read(path).unwrap().unwrap())
    };
    let initial = stamps();

    assert!(operation(&parent, BACKUP, &folder, unexpected).is_err());
    fs::write(&settings, SOURCE).unwrap();
    let original = FileStamp::read(&settings).unwrap();
    let cancel = operation(&parent, BACKUP, &folder, |details, _| {
        assert!(details.starts_with(&format!(
            "status=ready source_bytes={} write_bytes=",
            SOURCE.len()
        )));
        assert!(
            details.ends_with(" omitted=1")
                && !details.contains("unshared")
                && !details.contains("future")
        );
        Ok(false)
    });
    assert!(cancel == Ok(None) && folder.read_dir().unwrap().count() == 0);
    save(&parent, &folder);
    assert_eq!(FileStamp::read(&settings).unwrap(), original);
    assert_eq!(fs::read_to_string(&settings).unwrap(), SOURCE);
    assert_eq!(folder.read_dir().unwrap().count(), 1);
    let copy = fs::read_to_string(&saved).unwrap();
    for omitted in [
        "opaque",
        "future",
        "unshared",
        "disabled",
        "window-layout",
        "update-policy",
    ] {
        assert!(!copy.contains(omitted));
    }
    {
        let profile = reopen(&parent);
        Config::open(&profile).unwrap().backup().unwrap();
        assert_eq!(fs::read_to_string(root.join(FILE)).unwrap(), copy);
    }
    let before = FileStamp::read(&saved).unwrap();
    for flag in [BACKUP, RESTORE] {
        let repeated = operation(&parent, flag, &folder, |details, code| {
            assert!(
                details.starts_with("status=already-matches ")
                    && details.contains(" write_bytes=0 ")
            );
            approve(details, code)
        });
        assert_eq!(
            repeated.unwrap().as_deref(),
            Some("outcome=already-matches")
        );
        assert_eq!(FileStamp::read(&settings).unwrap(), original);
        assert_eq!(FileStamp::read(&saved).unwrap(), before);
    }

    fs::rename(&settings, parent.join("original.toml")).unwrap();
    fs::write(root.join(FILE), b"unavailable internal copy").unwrap();
    assert!(
        operation(&parent, RESTORE, &folder, |_, _| Ok(false)) == Ok(None) && !settings.exists()
    );
    assert_eq!(
        operation(&parent, RESTORE, &folder, approve)
            .unwrap()
            .as_deref(),
        Some("outcome=restored")
    );
    let profile = reopen(&parent);
    let opened = Config::open(&profile).unwrap();
    assert!(opened.preferences().seek_step == 2.5 && !opened.preferences().resume_playback);
    assert!(!fs::read_to_string(&settings).unwrap().contains("future"));
    assert_eq!(
        fs::read(root.join(FILE)).unwrap(),
        b"unavailable internal copy"
    );
    assert_eq!(
        (FileStamp::read(&saved).unwrap(), stamps()),
        (before, initial)
    );
}

#[test]
fn changes_during_review_block_creation_even_for_identical_replacements_and_retries() {
    let (_temp, parent, root, folder) = folders();
    let (settings, saved) = (root.join("settings.toml"), folder.join(FILE));
    fs::write(&settings, SOURCE).unwrap();
    let stale = operation(&parent, BACKUP, &folder, |details, code| {
        fs::rename(&settings, parent.join("previous.toml")).unwrap();
        fs::write(&settings, SOURCE).unwrap();
        approve(details, code)
    });
    assert!(stale == Err(CHANGED) && !saved.exists());
    let occupied = operation(&parent, BACKUP, &folder, |details, code| {
        fs::write(&saved, b"another backup").unwrap();
        approve(details, code)
    });
    assert!(occupied == Err(CHANGED) && fs::read(&saved).unwrap() == b"another backup");
    fs::rename(&saved, parent.join("previous.json")).unwrap();
    save(&parent, &folder);
    let bytes = fs::read(&saved).unwrap();
    for (index, flag) in [BACKUP, RESTORE, RESTORE].into_iter().enumerate() {
        if index == 2 {
            fs::rename(&settings, parent.join("lost.toml")).unwrap();
        }
        let replaced = operation(&parent, flag, &folder, |details, code| {
            fs::rename(&saved, parent.join(format!("saved-{index}"))).unwrap();
            fs::write(&saved, &bytes).unwrap();
            approve(details, code)
        });
        assert_eq!((replaced, settings.exists()), (Err(CHANGED), index < 2));
    }
    let raced = operation(&parent, RESTORE, &folder, |details, code| {
        fs::write(&settings, b"seek_step=10\n").unwrap();
        approve(details, code)
    });
    assert!(raced == Err(CHANGED) && fs::read_to_string(&settings).unwrap() == "seek_step=10\n");
    assert_eq!(fs::read(&saved).unwrap(), bytes);
}

#[test]
fn corrupt_foreign_and_conflicting_copies_leave_both_originals_and_library_archives_intact() {
    let (_temp, parent, root, folder) = folders();
    let (settings, saved) = (root.join("settings.toml"), folder.join(FILE));
    for source in ["", "seek_step=[", "[future]\nopaque = 3\n"] {
        fs::write(&settings, source).unwrap();
        assert!(operation(&parent, BACKUP, &folder, unexpected).is_err());
        assert!(fs::read_to_string(&settings).unwrap() == source && !saved.exists());
    }
    fs::write(&settings, SOURCE).unwrap();
    save(&parent, &folder);
    let original = fs::read(&saved).unwrap();
    let other = parent.join("other");
    fs::create_dir(&other).unwrap();
    let unrelated = initialize(&other);
    assert!(operation(&other, RESTORE, &folder, unexpected).is_err());
    assert!(!unrelated.join("settings.toml").exists());

    let library = parent.join("library");
    fs::create_dir(&library).unwrap();
    operation(&parent, "--backup-profile", &library, approve)
        .unwrap()
        .unwrap();
    let nested = library.join("works");
    fs::create_dir_all(&nested).unwrap();
    for dir in [&library, &nested] {
        assert_eq!(operation(&parent, BACKUP, dir, unexpected), Err(CONFLICT));
        assert!(!dir.join(FILE).exists());
    }
    let old = legacy(&parent);
    assert!(operation(&parent, BACKUP, &old, unexpected).is_err() && !old.join(FILE).exists());

    fs::write(&settings, b"seek_step=14\n").unwrap();
    for flag in [BACKUP, RESTORE] {
        assert_eq!(operation(&parent, flag, &folder, unexpected), Err(CONFLICT));
    }
    assert_eq!(fs::read(&saved).unwrap(), original);
    fs::write(&settings, b"broken = [").unwrap();
    assert!(operation(&parent, RESTORE, &folder, unexpected).is_err());
    assert_eq!(fs::read(&settings).unwrap(), b"broken = [");
    fs::write(&settings, SOURCE).unwrap();
    for damaged in [b"{".as_slice(), &original[..original.len() - 1]] {
        fs::write(&saved, damaged).unwrap();
        for flag in [BACKUP, RESTORE] {
            assert!(operation(&parent, flag, &folder, unexpected).is_err());
        }
        assert!(
            fs::read(&saved).unwrap() == damaged
                && fs::read_to_string(&settings).unwrap() == SOURCE
        );
    }
}
