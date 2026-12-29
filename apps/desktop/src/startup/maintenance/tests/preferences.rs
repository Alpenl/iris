use super::*;
use iris_data::config::Config;

const BACKUP: &str = "--backup-preferences";
const RESTORE: &str = "--restore-preferences";
const FILE: &str = "preferences.backup.json";
const SOURCE: &str =
    "seek_step=2.5\r\nresume_playback=false\r\n[future]\r\nopaque='unshared marker'\r\n";

fn folders(parent: &Path) -> (PathBuf, PathBuf) {
    let root = initialize(parent);
    let copy = parent.join("prefs #1");
    fs::create_dir(&copy).unwrap();
    (root, copy)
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
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let (root, folder) = folders(&parent);
    let settings = root.join("settings.toml");
    let saved = folder.join(FILE);
    let library = root.join("library.sqlite3");
    let untouched = [
        library,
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

    // A missing document cannot become a backup of factory defaults.
    assert!(operation(&parent, BACKUP, &folder, unexpected).is_err());
    fs::write(&settings, SOURCE).unwrap();
    let original = FileStamp::read(&settings).unwrap();
    let cancel = operation(&parent, BACKUP, &folder, |details, _| {
        assert!(details.starts_with(&format!(
            "status=ready source_bytes={} write_bytes=",
            SOURCE.len()
        )));
        assert!(details.ends_with(" omitted=1"));
        assert!(!details.contains("unshared") && !details.contains("future"));
        Ok(false)
    });
    assert_eq!(cancel, Ok(None));
    assert_eq!(folder.read_dir().unwrap().count(), 0);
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
        let profile = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
        Config::open(&profile).unwrap().backup().unwrap();
        assert_eq!(fs::read_to_string(root.join(FILE)).unwrap(), copy);
    }
    let before = FileStamp::read(&saved).unwrap();
    for flag in [BACKUP, RESTORE] {
        let repeated = operation(&parent, flag, &folder, |details, code| {
            assert!(details.starts_with("status=already-matches "));
            assert!(details.contains(" write_bytes=0 "));
            approve(details, code)
        });
        assert_eq!(
            repeated.unwrap().as_deref(),
            Some("outcome=already-matches")
        );
        assert_eq!(FileStamp::read(&settings).unwrap(), original);
        assert_eq!(FileStamp::read(&saved).unwrap(), before);
    }

    // Displace this synthetic original only. The internal backup is unrelated.
    fs::rename(&settings, parent.join("original.toml")).unwrap();
    fs::write(root.join(FILE), b"unavailable internal copy").unwrap();
    assert_eq!(
        operation(&parent, RESTORE, &folder, |_, _| Ok(false)),
        Ok(None)
    );
    assert!(!settings.exists());
    let restored = operation(&parent, RESTORE, &folder, approve).unwrap();
    assert_eq!(restored.as_deref(), Some("outcome=restored"));
    let profile = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
    let opened = Config::open(&profile).unwrap();
    assert_eq!(opened.preferences().seek_step, 2.5);
    assert!(!opened.preferences().resume_playback);
    assert!(!fs::read_to_string(&settings).unwrap().contains("future"));
    assert_eq!(
        fs::read(root.join(FILE)).unwrap(),
        b"unavailable internal copy"
    );
    assert_eq!(FileStamp::read(&saved).unwrap(), before);
    assert_eq!(stamps(), initial);
}

#[test]
fn changes_during_review_block_creation_even_for_identical_replacements_and_retries() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let (root, folder) = folders(&parent);
    let settings = root.join("settings.toml");
    let saved = folder.join(FILE);
    fs::write(&settings, SOURCE).unwrap();
    let stale = operation(&parent, BACKUP, &folder, |details, code| {
        fs::rename(&settings, parent.join("previous.toml")).unwrap();
        fs::write(&settings, SOURCE).unwrap();
        approve(details, code)
    });
    assert_eq!(stale, Err(CHANGED));
    assert!(!saved.exists());
    let occupied = operation(&parent, BACKUP, &folder, |details, code| {
        fs::write(&saved, b"another backup").unwrap();
        approve(details, code)
    });
    assert_eq!(occupied, Err(CHANGED));
    assert_eq!(fs::read(&saved).unwrap(), b"another backup");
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
        assert_eq!(replaced, Err(CHANGED));
        assert_eq!(settings.exists(), index < 2);
    }
    let raced = operation(&parent, RESTORE, &folder, |details, code| {
        fs::write(&settings, b"seek_step=10\n").unwrap();
        approve(details, code)
    });
    assert_eq!(raced, Err(CHANGED));
    assert_eq!(fs::read_to_string(&settings).unwrap(), "seek_step=10\n");
    assert_eq!(fs::read(&saved).unwrap(), bytes);
}

#[test]
fn corrupt_foreign_and_conflicting_copies_leave_both_originals_and_library_archives_intact() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let (root, folder) = folders(&parent);
    let settings = root.join("settings.toml");
    let saved = folder.join(FILE);
    for source in ["", "seek_step=[", "[future]\nopaque = 3\n"] {
        fs::write(&settings, source).unwrap();
        assert!(operation(&parent, BACKUP, &folder, unexpected).is_err());
        assert_eq!(fs::read_to_string(&settings).unwrap(), source);
        assert!(!saved.exists());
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
    assert_eq!(
        operation(&parent, BACKUP, &library, unexpected),
        Err(CONFLICT)
    );
    assert!(!library.join(FILE).exists());
    let nested = library.join("works");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(
        operation(&parent, BACKUP, &nested, unexpected),
        Err(CONFLICT)
    );
    assert!(!nested.join(FILE).exists());
    let old = legacy(&parent);
    assert!(operation(&parent, BACKUP, &old, unexpected).is_err());
    assert!(!old.join(FILE).exists());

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
        assert_eq!(fs::read(&saved).unwrap(), damaged);
        assert_eq!(fs::read_to_string(&settings).unwrap(), SOURCE);
    }
}
