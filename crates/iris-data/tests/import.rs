//! Every path and byte is synthetic. No discovery of a local Iris installation.
use iris_data::{
    Profile, ProfileMode,
    config::{Change, Config, Preferences},
    import::{ImportError, Outcome, Status, preview},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const LOCKS: [&str; 2] = [".iris-instance.lock", ".iris-profile-restore.lock"];
const LEGACY: &str = "# Synthetic subset of the a0453e73 settings writer\n\
    remember_window_size = false\nseek_step = 2.5\nresume_playback = false\n\
    simultaneous_playback = false\nfullscreen_hide_ms = 3400\n\
    always_on_top_mode = while_playing\nfit_window_to_video = on\nwindow_frame = frameless\nopen_window_size = 150%\n\
    privacy_mode = true\ntelemetry_enabled = true\ntelemetry_errors = true\n\
    plugin_developer_mode = true\nunknown.future = discarded=example\n\
    account_token = synthetic-only\n";

fn setup(parent: &Path) -> (PathBuf, Profile) {
    let source = parent.join("legacy");
    fs::create_dir(&source).unwrap();
    for lock in LOCKS {
        fs::write(source.join(lock), []).unwrap();
    }
    fs::write(source.join("settings.conf"), LEGACY).unwrap();
    fs::write(source.join("not-settings"), b"leave this alone").unwrap();
    let profile = Profile::open(parent, ProfileMode::Normal).unwrap();
    (source, profile)
}

fn contents(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    path.read_dir()
        .unwrap()
        .map(|entry| {
            let file = entry.unwrap().path();
            let b = if file.metadata().unwrap().len() == 0 {
                Vec::new()
            } else {
                fs::read(&file).unwrap()
            };
            (file, b)
        })
        .collect()
}

#[test]
fn active_confirmation_rechecks_both_the_live_writer_and_the_disk_before_any_edit() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let settings = profile.root().unwrap().join("settings.toml");
    let mut writer = Config::open(&profile).unwrap();
    let base = writer.revision();
    let mut stale = preview(&source, &profile).unwrap();
    fs::write(&settings, "seek_step = 12.0\n").unwrap();
    assert_eq!(
        stale.confirm_active(&mut writer),
        Err(ImportError::TargetChanged)
    );
    assert_eq!(writer.revision(), base);
    assert_eq!(fs::read_to_string(&settings).unwrap(), "seek_step = 12.0\n");
    fs::remove_file(&settings).unwrap();
    let mut plan = preview(&source, &profile).unwrap();
    assert_eq!(plan.confirm_active(&mut writer), Ok(Outcome::Imported));
    let imported = writer.revision();
    assert_ne!(base, imported);
    assert_eq!(writer.preferences().seek_step, 2.5);
    assert!(writer.commit(base, &[Change::SeekStep(20.)]).is_err());
    assert_eq!(writer.revision(), imported);
    writer
        .commit(base, &[Change::Theme("oled".into())])
        .unwrap();
    assert_eq!(writer.preferences().seek_step, 2.5);
    assert_eq!(writer.preferences().theme, "oled");
    assert_eq!(
        Config::open(&profile).unwrap().preferences(),
        writer.preferences()
    );
    fs::remove_file(&settings).unwrap();
    let mut detached = preview(&source, &profile).unwrap();
    assert_eq!(detached.status(), Status::Ready);
    assert_eq!(
        detached.confirm_active(&mut writer),
        Err(ImportError::TargetChanged)
    );
    assert!(!settings.exists());
}

#[test]
fn confirm_only_the_allowlist_and_retry_without_rewriting_either_side() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let original = contents(&source);
    let root = profile.root().unwrap();
    let before = contents(root);
    let mut plan = preview(&source, &profile).unwrap();
    let transaction = plan.transaction_id();
    let expected_len = plan.write_bytes();
    assert_eq!(plan.status(), Status::Ready);
    assert_eq!(plan.source(), source.canonicalize().unwrap());
    assert_eq!(plan.source_bytes(), LEGACY.len() as u64);
    assert_eq!(plan.changes().len(), 9);
    assert_eq!(plan.difference_count(), 9);
    assert_eq!(plan.omitted(), 6);
    assert_eq!(plan.current(), &Preferences::default());
    assert_eq!(original, contents(&source));
    assert_eq!(before, contents(root));

    assert_eq!(plan.confirm(&profile), Ok(Outcome::Imported));
    let settings = root.join("settings.toml");
    let stamp = iris_base::fs_util::FileStamp::read(&settings).unwrap();
    let text = fs::read_to_string(&settings).unwrap();
    assert_eq!(text.lines().count(), 9);
    assert_eq!(text.len(), expected_len);
    assert_eq!(plan.write_bytes(), 0);
    assert_eq!(contents(root).len(), before.len() + 1);
    for forbidden in "privacy|telemetry|plugin|unknown|account|synthetic|discarded".split('|') {
        assert!(!text.contains(forbidden));
    }
    assert_eq!(
        *Config::open(&profile).unwrap().preferences(),
        Preferences {
            seek_step: 2.5,
            resume_playback: false,
            simultaneous_playback: false,
            remember_window_size: false,
            always_on_top_mode: "while_playing".to_owned(),
            open_window_size: "150%".to_owned(),
            fit_window_to_video: true,
            frameless_window: true,
            fullscreen_hide_ms: 3400,
            ..Preferences::default()
        }
    );

    assert_eq!(plan.confirm(&profile), Ok(Outcome::AlreadyMatches));
    assert_eq!(plan.transaction_id(), transaction);
    let mut again = preview(&source, &profile).unwrap();
    assert_ne!(again.transaction_id(), transaction);
    assert_eq!(again.status(), Status::AlreadyMatches);
    assert_eq!(again.difference_count(), 0);
    assert_eq!(again.confirm(&profile), Ok(Outcome::AlreadyMatches));
    assert_eq!(
        stamp,
        iris_base::fs_util::FileStamp::read(&settings).unwrap()
    );
    assert_eq!(original, contents(&source));
}

#[test]
fn cancellation_needs_neither_a_source_nor_a_new_write() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let before = contents(profile.root().unwrap());
    let plan = preview(&source, &profile).unwrap();
    fs::rename(source, temp.path().join("disconnected")).unwrap();
    plan.cancel();
    assert_eq!(before, contents(profile.root().unwrap()));
}

#[test]
fn active_legacy_writers_and_unfinished_transactions_block_both_steps() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let err = || preview(&source, &profile).err();
    for lock in LOCKS {
        let mut plan = preview(&source, &profile).unwrap();
        let active = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(source.join(lock))
            .unwrap();
        active.try_lock().unwrap();
        assert_eq!(err(), Some(ImportError::Busy));
        assert_eq!(plan.confirm(&profile), Err(ImportError::Busy));
        drop(active);
        assert_eq!(plan.status(), Status::Expired);
        assert_eq!(plan.confirm(&profile), Err(ImportError::Expired));
    }
    for name in [".iris-profile-restore", ".iris-portable-import"] {
        let mut plan = preview(&source, &profile).unwrap();
        let journal = source.join(name);
        fs::create_dir(&journal).unwrap();
        assert_eq!(err(), Some(ImportError::Unfinished));
        assert_eq!(plan.confirm(&profile), Err(ImportError::Unfinished));
        fs::rename(journal, temp.path().join(name)).unwrap();
    }
    for name in LOCKS {
        let lock = source.join(name);
        fs::rename(&lock, temp.path().join(name)).unwrap();
        assert_eq!(err(), Some(ImportError::Unavailable));
        assert!(!lock.exists());
        fs::rename(temp.path().join(name), lock).unwrap();
    }
    assert!(!profile.root().unwrap().join("settings.toml").exists());
}

#[test]
fn source_replacement_even_with_identical_bytes_or_changed_omissions_requires_a_new_preview() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    for name in ["settings.conf", LOCKS[0], LOCKS[1]] {
        let path = source.join(name);
        let mut plan = preview(&source, &profile).unwrap();
        fs::rename(&path, temp.path().join(name)).unwrap();
        fs::copy(temp.path().join(name), &path).unwrap();
        assert_eq!(plan.confirm(&profile), Err(ImportError::SourceChanged));
    }
    let mut plan = preview(&source, &profile).unwrap();
    let changed = LEGACY.replace("discarded", "unmatched");
    fs::write(source.join("settings.conf"), &changed).unwrap();
    assert_eq!(plan.confirm(&profile), Err(ImportError::SourceChanged));
    assert_eq!(
        fs::read_to_string(source.join("settings.conf")).unwrap(),
        changed
    );
    assert!(!profile.root().unwrap().join("settings.toml").exists());
}

#[test]
fn a_changed_target_or_reopened_profile_cannot_be_overwritten() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let mut plan = preview(&source, &profile).unwrap();
    drop(profile);
    let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
    assert_eq!(plan.confirm(&profile), Err(ImportError::TargetChanged));
    let mut plan = preview(&source, &profile).unwrap();
    let mut config = Config::open(&profile).unwrap();
    config
        .commit(config.revision(), &[Change::SeekStep(20.)])
        .unwrap();
    let settings = profile.root().unwrap().join("settings.toml");
    let text = fs::read_to_string(&settings).unwrap() + "\n# preserve\nfuture_option = 42\n";
    fs::write(&settings, &text).unwrap();
    assert_eq!(plan.confirm(&profile), Err(ImportError::TargetChanged));

    let mut conflict = preview(&source, &profile).unwrap();
    assert_eq!(conflict.current().seek_step, 20.);
    assert_eq!(conflict.status(), Status::Conflict);
    assert_eq!(conflict.write_bytes(), 0);
    assert_eq!(conflict.confirm(&profile), Err(ImportError::Conflict));
    assert_eq!(fs::read_to_string(settings).unwrap(), text);
    assert_eq!(
        fs::read_to_string(source.join("settings.conf")).unwrap(),
        LEGACY
    );
}

#[test]
fn malformed_or_ambiguous_sources_never_fall_back_to_next_defaults() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let path = source.join("settings.conf");
    let err = || preview(&source, &profile).err();
    let cases = "no-equals\n|seek_step=NaN\n|seek_step=3\r\r\n|seek_step=3\u{000b}\n|seek_step=3\u{2028}\n|seek_step=3\n# x\rprivacy_mode=bad\n|seek_step=1.234\n|seek_step=61\n|seek_step=8\nseek_step=8\n|seek_step=3\nbad key=value\n|seek_step=3\nprivacy_mode=unknown\n|seek_step=3\nui_size=unsupported\n|seek_step=3\nscreenshot_dir=relative/path\n|seek_step=3\ntelemetry_errors=yes\n|seek_step=3\nunknown=one\nunknown=two\n|seek_step=3\nunknown=bad\0value\n|resume_playback=true\nfit_window_to_video=true\n|simultaneous_playback=1\n|always_on_top_mode=auto\n|open_window_size=500%\n|fullscreen_hide_ms=900\n|remember_window_size=true";
    for bad in cases.split('|') {
        fs::write(&path, bad).unwrap();
        assert_eq!(err(), Some(ImportError::InvalidSource));
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
    let many: String = (0..257).map(|n| format!("future_{n}=x\n")).collect();
    for skipped in [format!("unknown={}\n", "x".repeat(4097)), many] {
        fs::write(&path, format!("seek_step=3\n{skipped}")).unwrap();
        assert_eq!(err(), Some(ImportError::InvalidSource));
    }
    fs::write(&path, b"seek_step=3\n#\xff\n").unwrap();
    assert_eq!(err(), Some(ImportError::InvalidSource));
    fs::write(&path, "telemetry_enabled=false\n").unwrap();
    assert_eq!(err(), Some(ImportError::NoPreferences));
    fs::File::create(&path)
        .unwrap()
        .set_len((2 << 20) + 1)
        .unwrap();
    assert_eq!(err(), Some(ImportError::InvalidSource));
    assert!(!profile.root().unwrap().join("settings.toml").exists());
}

#[test]
fn only_an_explicit_disjoint_source_with_single_link_files_is_accepted() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let err = |p: &Path| preview(p, &profile).err();
    for rejected in [Path::new("legacy"), temp.path(), profile.root().unwrap()] {
        assert_eq!(err(rejected), Some(ImportError::Unavailable));
    }
    let settings = source.join("settings.conf");
    fs::hard_link(&settings, temp.path().join("other")).unwrap();
    assert_eq!(err(&source), Some(ImportError::Unavailable));
    #[cfg(unix)]
    {
        fs::rename(&settings, source.join("detached")).unwrap();
        std::os::unix::fs::symlink(source.join("detached"), &settings).unwrap();
        assert_eq!(err(&source), Some(ImportError::Unavailable));
    }
    assert!(!profile.root().unwrap().join("settings.toml").exists());
}

#[cfg(unix)]
#[test]
fn read_only_legacy_files_are_sufficient_and_unlisted_defaults_are_not_inferred() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let settings = source.join("settings.conf");
    fs::write(&settings, b"  # synthetic partial\r\nseek_step = 1.25\r\n").unwrap();
    for name in [LOCKS[0], LOCKS[1], "settings.conf"] {
        fs::set_permissions(source.join(name), fs::Permissions::from_mode(0o400)).unwrap();
    }
    let before = contents(&source);
    let mut plan = preview(&source, &profile).unwrap();
    assert_eq!(plan.changes().len(), 1);
    assert_eq!(plan.confirm(&profile), Ok(Outcome::Imported));
    let config = Config::open(&profile).unwrap();
    assert_eq!(config.preferences().seek_step, 1.25);
    assert!(config.preferences().simultaneous_playback);
    assert_eq!(contents(&source), before);
    let output = fs::read_to_string(profile.root().unwrap().join("settings.toml")).unwrap();
    assert_eq!(output.lines().count(), 1);
}

#[test]
fn a_deliberate_second_copy_needs_an_independent_destination() {
    let temp = tempfile::tempdir().unwrap();
    let (source, first) = setup(temp.path());
    let mut stale = preview(&source, &first).unwrap();
    preview(&source, &first).unwrap().confirm(&first).unwrap();
    assert_eq!(stale.confirm(&first), Err(ImportError::TargetChanged));
    let first_copy = contents(first.root().unwrap());

    fs::write(source.join("settings.conf"), b"seek_step = 12\n").unwrap();
    let updated = contents(&source);
    let mut plan = preview(&source, &first).unwrap();
    assert_eq!(plan.status(), Status::Conflict);
    assert_eq!(plan.confirm(&first), Err(ImportError::Conflict));

    let parent = temp.path().join("independent");
    fs::create_dir(&parent).unwrap();
    let second = Profile::open(&parent, ProfileMode::Normal).unwrap();
    let mut copy = preview(&source, &second).unwrap();
    assert_eq!(copy.confirm(&second), Ok(Outcome::Imported));
    assert_eq!(Config::open(&second).unwrap().preferences().seek_step, 12.);
    assert_eq!(first_copy, contents(first.root().unwrap()));
    assert_eq!(updated, contents(&source));
}

#[test]
fn a_damaged_destination_expires_consent_even_when_the_file_is_removed_again() {
    let temp = tempfile::tempdir().unwrap();
    let (source, profile) = setup(temp.path());
    let before = contents(&source);
    let path = profile.root().unwrap().join("settings.toml");
    let mut plan = preview(&source, &profile).unwrap();
    fs::write(&path, b"seek_step = [").unwrap();
    assert_eq!(plan.confirm(&profile), Err(ImportError::TargetChanged));
    assert_eq!(plan.status(), Status::Expired);
    assert_eq!(fs::read(&path).unwrap(), b"seek_step = [");
    fs::rename(&path, temp.path().join("recover.toml")).unwrap();
    assert_eq!(plan.confirm(&profile), Err(ImportError::Expired));
    assert!(!path.exists());
    assert_eq!(contents(&source), before);
}
