use iris_data::{
    Profile, ProfileMode,
    config::{Change, Config, DeviceFile},
};
use std::fs;

#[test]
fn independent_edits_merge_but_stale_aba_and_profile_switches_do_not() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let mut config = Config::open(&profile).unwrap();
    let before = config.revision();
    let changed = config.commit(before, &[Change::SeekStep(10.)]).unwrap();
    config
        .commit(before, &[Change::SimultaneousPlayback(false)])
        .unwrap();
    config.commit(changed, &[Change::SeekStep(5.)]).unwrap();
    assert!(config.commit(before, &[Change::SeekStep(30.)]).is_err());
    assert_eq!(config.preferences().seek_step, 5.);
    assert!(!config.preferences().simultaneous_playback);
    let delayed = config.revision();
    drop(config);
    drop(profile);
    let reopened = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let mut config = Config::open(&reopened).unwrap();
    assert!(!config.preferences().simultaneous_playback);
    assert!(
        config
            .commit(delayed, &[Change::RememberWindowSize(false)])
            .is_err()
    );
    assert!(config.preferences().remember_window_size);
}

#[test]
fn editing_keeps_unknown_keys_comments_and_line_endings_byte_for_byte() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let path = profile.root().unwrap().join("settings.toml");
    let raw = "# note\r\nseek_step = 2.5  # seconds\r\n[future]\r\n'quoted.key' = [0xFF, 0o7]\r\n";
    fs::write(&path, raw).unwrap();
    let mut config = Config::open(&profile).unwrap();
    config
        .commit(config.revision(), &[Change::SeekStep(1.25)])
        .unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        raw.replace("2.5", "1.25")
    );
    config
        .commit(config.revision(), &[Change::RememberWindowSize(false)])
        .unwrap();
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .ends_with(&raw.replace("2.5", "1.25"))
    );
}

#[test]
fn malformed_truncated_and_unrepresentable_input_is_preserved() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let path = profile.root().unwrap().join("settings.toml");
    for bad in [
        b"".as_slice(),
        b"\xff",
        b"bad = [",
        b"seek_step = 2\nseek_step = 3\n",
        b"seek_step = nan",
        b"seek_step = 61",
        b"fullscreen_hide_ms = 900",
        b"resume_playback = 0",
        b"always_on_top_mode = 'invalid'",
        b"unknown = { a = 1, a = 2 }",
    ] {
        fs::write(&path, bad).unwrap();
        assert!(Config::open(&profile).is_err());
        assert_eq!(fs::read(&path).unwrap(), bad);
    }
    let oversized = vec![b' '; 1024 * 1024 + 1];
    fs::write(&path, &oversized).unwrap();
    assert!(Config::open(&profile).is_err());
    assert_eq!(fs::read(&path).unwrap(), oversized);
}

#[test]
fn a_changed_file_blocks_commit_even_after_an_identical_replacement() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let path = profile.root().unwrap().join("settings.toml");
    let mut config = Config::open(&profile).unwrap();
    fs::write(&path, "seek_step = 5\n").unwrap();
    assert!(
        config
            .commit(config.revision(), &[Change::SeekStep(9.)])
            .is_err()
    );
    let mut config = Config::open(&profile).unwrap();
    let revision = config.revision();
    fs::rename(&path, path.with_extension("old")).unwrap();
    fs::write(&path, "seek_step = 5\n").unwrap();
    assert!(config.commit(revision, &[Change::SeekStep(10.)]).is_err());
    assert_eq!(config.revision(), revision);
    assert_eq!(fs::read(&path).unwrap(), b"seek_step = 5\n");
    assert!(config.backup().is_err());
    assert!(
        !profile
            .root()
            .unwrap()
            .join("preferences.backup.json")
            .exists()
    );
}

#[test]
fn patches_are_atomic_and_distinct_handles_cannot_overwrite_each_other() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let path = profile.root().unwrap().join("settings.toml");
    let mut first = Config::open(&profile).unwrap();
    let mut second = Config::open(&profile).unwrap();
    let revision = first.revision();
    for edits in [
        [
            Change::RememberWindowSize(false),
            Change::SeekStep(f64::NAN),
        ],
        [Change::SeekStep(4.), Change::SeekStep(6.)],
        [
            Change::ResumePlayback(false),
            Change::OpenWindowSize("500%".into()),
        ],
    ] {
        assert!(first.commit(revision, &edits).is_err());
        assert!(!path.exists());
        assert_eq!(first.revision(), revision);
    }
    first
        .commit(
            revision,
            &[Change::SeekStep(10.), Change::ResumePlayback(false)],
        )
        .unwrap();
    assert!(
        second
            .commit(second.revision(), &[Change::SeekStep(20.)])
            .is_err()
    );
    let final_read = Config::open(&profile).unwrap();
    assert_eq!(final_read.preferences().seek_step, 10.);
    assert!(!final_read.preferences().resume_playback);
}

#[test]
fn restore_rechecks_both_files_and_only_replays_known_portable_preferences() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let root = profile.root().unwrap();
    let settings = root.join("settings.toml");
    let backup = root.join("preferences.backup.json");
    let future = "[foreign]\nopaque = 'device specific'\n";
    fs::write(&settings, format!("seek_step = 12\n{future}")).unwrap();
    fs::write(root.join("window-layout.json"), b"device geometry").unwrap();
    let mut config = Config::open(&profile).unwrap();
    config.backup().unwrap();
    let backup_text = fs::read_to_string(&backup).unwrap();
    assert!(!backup_text.contains("device"));
    assert!(!backup_text.contains("opaque"));
    let stale = config.preview_restore().unwrap();
    config
        .commit(config.revision(), &[Change::SeekStep(6.)])
        .unwrap();
    assert!(config.restore(stale).is_err());
    let stale = config.preview_restore().unwrap();
    fs::rename(&backup, root.join("original.json")).unwrap();
    fs::write(&backup, &backup_text).unwrap();
    assert!(config.restore(stale).is_err());
    assert_eq!(config.preferences().seek_step, 6.);
    let selected = config.preview_restore().unwrap();
    assert_eq!(selected.preferences().seek_step, 12.);
    let before = config.revision();
    config.restore(selected).unwrap();
    assert!(
        config
            .commit(before, &[Change::ResumePlayback(false)])
            .is_err()
    );
    assert_eq!(Config::open(&profile).unwrap().preferences().seek_step, 12.);
    assert!(fs::read_to_string(&settings).unwrap().ends_with(future));
    assert_eq!(
        fs::read(root.join("window-layout.json")).unwrap(),
        b"device geometry"
    );
    let stale = config.preview_restore().unwrap();
    fs::write(&settings, b"truncated = [").unwrap();
    assert!(config.restore(stale).is_err());
    assert_eq!(fs::read(settings).unwrap(), b"truncated = [");
}

#[test]
fn backup_corruption_and_cross_profile_replay_are_rejected() {
    let scratch = tempfile::tempdir().unwrap();
    let a = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let b = Profile::open_portable(scratch.path(), ProfileMode::Normal).unwrap();
    let mut config = Config::open(&a).unwrap();
    config
        .commit(config.revision(), &[Change::SeekStep(7.)])
        .unwrap();
    config.backup().unwrap();
    let backup = a.root().unwrap().join("preferences.backup.json");
    let foreign = b.root().unwrap().join("preferences.backup.json");
    fs::copy(&backup, &foreign).unwrap();
    assert!(Config::open(&b).unwrap().preview_restore().is_err());
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&backup).unwrap()).unwrap();
    record["payload"]["preferences"]["seek_step"] = 11.into();
    let bad = serde_json::to_vec(&record).unwrap();
    fs::write(&backup, &bad).unwrap();
    assert!(config.preview_restore().is_err());
    assert!(config.backup().is_err());
    assert_eq!(fs::read(backup).unwrap(), bad);
}

#[test]
fn window_json_must_be_valid_and_losslessly_decoded_before_publication() {
    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
    struct Geometry {
        width: u32,
    }
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let path = profile.root().unwrap().join("window-layout.json");
    let mut layout = DeviceFile::layout(&profile).unwrap();
    let geometry = Geometry { width: 720 };
    assert!(layout.commit(&geometry).is_err());
    assert_eq!(layout.read::<Geometry>().unwrap(), None);
    layout.commit(&geometry).unwrap();
    assert_eq!(layout.read::<Geometry>().unwrap().as_ref(), Some(&geometry));
    for bytes in [
        r#"{"width":640,"unknown":7}"#,
        r#"{"width":640,"width":800}"#,
        r#"{"width":"#,
    ] {
        fs::write(&path, bytes).unwrap();
        assert!(layout.commit(&geometry).is_err());
        let mut current = DeviceFile::layout(&profile).unwrap();
        assert!(current.read::<Geometry>().is_err());
        assert!(current.commit(&geometry).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
}

#[cfg(unix)]
#[test]
fn readonly_targets_and_links_are_never_followed_or_replaced() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let settings = profile.root().unwrap().join("settings.toml");
    let mut config = Config::open(&profile).unwrap();
    config
        .commit(config.revision(), &[Change::SeekStep(9.)])
        .unwrap();
    assert_eq!(
        fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let original = fs::read(&settings).unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(
        config
            .commit(config.revision(), &[Change::SeekStep(15.)])
            .is_err()
    );
    assert_eq!(fs::read(&settings).unwrap(), original);
    let outside = scratch.path().join("outside");
    fs::rename(&settings, &outside).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&outside, &settings).unwrap();
    assert!(Config::open(&profile).is_err());
    fs::rename(&settings, scratch.path().join("extra-link")).unwrap();
    symlink(&outside, &settings).unwrap();
    assert!(Config::open(&profile).is_err());
    assert_eq!(fs::read(outside).unwrap(), original);
}

#[test]
fn extended_preferences_validate_bounds_fonts_and_paths_and_roundtrip_backup() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let mut config = Config::open(&profile).unwrap();
    let rev = config.revision();
    let abs_dir = scratch.path().join("shots").to_string_lossy().into_owned();
    let long_font = "A".repeat(81);
    for bad in [
        Change::Language("fr".into()),
        Change::StartWindow("maximized".into()),
        Change::OsdPosition("center".into()),
        Change::FullscreenClock("full".into()),
        Change::UiFont("".into()),
        Change::UiFont("irf-internal".into()),
        Change::UiFont("IRF-Bold".into()),
        Change::UiFont(" Inter".into()),
        Change::UiFont("Bad\nFont".into()),
        Change::UiFont(long_font.clone()),
        Change::MonoFont("irf-mono".into()),
        Change::SubFont("irf-sub".into()),
        Change::SubFont("Bad\u{2028}Font".into()),
        Change::SubFont(long_font),
        Change::ScreenshotFormat("bmp".into()),
        Change::ScreenshotDir("relative/shots".into()),
        Change::ScreenshotDir(format!("{abs_dir} ")),
        Change::ScreenshotDir(format!("{abs_dir}\n")),
        Change::PhotoDefaultView("width".into()),
        Change::PhotoDblclick("zoom".into()),
        Change::SubLang("jp".into()),
        Change::SubBorder(-0.1),
        Change::SubBorder(10.1),
        Change::SubBorder(f64::NAN),
        Change::SubShadow(10.5),
        Change::SubBgOpacity(101),
        Change::AssOverride("always".into()),
        Change::AudioPassthrough("hdmi".into()),
        Change::AudioGain(-12.5),
        Change::AudioGain(12.5),
        Change::DownmixCenter(13.0),
        Change::DownmixSurround(-13.0),
    ] {
        assert!(
            config.commit(rev, std::slice::from_ref(&bad)).is_err(),
            "{bad:?}"
        );
        assert_eq!(config.revision(), rev);
    }

    let ok = [
        Change::Language("system".into()),
        Change::StartWindow("default".into()),
        Change::MusicModeFit(true),
        Change::FineTools(true),
        Change::OsdPosition("bottom_center".into()),
        Change::FullscreenClock("hms".into()),
        Change::UiFont("Noto Sans CJK SC".into()),
        Change::MonoFont("JetBrains Mono".into()),
        Change::ScreenshotFormat("webp".into()),
        Change::ScreenshotDir(abs_dir.clone()),
        Change::ScreenshotClipboard(true),
        Change::PhotoDefaultView("actual".into()),
        Change::PhotoDblclick("follow".into()),
        Change::PhotoFilmstrip(false),
        Change::SubLang("zh-Hans".into()),
        Change::SubFont("Source Han Sans".into()),
        Change::SubBorder(2.5),
        Change::SubShadow(1.5),
        Change::SubBgOpacity(60),
        Change::AssOverride("force".into()),
        Change::AudioPitch(false),
        Change::AudioPassthrough("ac3_dts".into()),
        Change::AudioGain(-3.5),
        Change::DownmixNormalize(true),
        Change::DownmixLfe(true),
        Change::DownmixCenter(1.5),
        Change::DownmixSurround(-2.0),
    ];
    let after = config.commit(rev, &ok).unwrap();
    config.backup().unwrap();
    let expected = config.preferences().clone();
    assert_eq!(expected.screenshot_dir, abs_dir);
    assert_eq!(expected.sub_bg_opacity, 60);
    assert_eq!(expected.audio_gain, -3.5);
    let preview = config.preview_restore().unwrap();
    assert_eq!(preview.preferences(), &expected);
    config.commit(after, &[Change::SubFont("".into())]).unwrap();
    assert_eq!(config.preferences().sub_font, "");
    let restored = config.preview_restore().unwrap();
    config.restore(restored).unwrap();
    assert_eq!(Config::open(&profile).unwrap().preferences(), &expected);
}

#[test]
fn secondary_sub_pos_and_saved_keymap_presets_validate_fail_closed() {
    use iris_data::config::{KEYMAP_MAX_BYTES, SavedKeymap, SavedPresets};

    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let mut config = Config::open(&profile).unwrap();
    let rev = config.revision();
    assert_eq!(config.preferences().secondary_sub_pos, 0);
    assert!(config.commit(rev, &[Change::SecondarySubPos(151)]).is_err());
    let next = config.commit(rev, &[Change::SecondarySubPos(120)]).unwrap();
    assert_eq!(config.preferences().secondary_sub_pos, 120);
    config.commit(next, &[Change::SecondarySubPos(0)]).unwrap();

    for bad in [
        SavedKeymap {
            scheme: "".into(),
            payload: "{}".into(),
        },
        SavedKeymap {
            scheme: "bad scheme".into(),
            payload: "{}".into(),
        },
        SavedKeymap {
            scheme: "iris".into(),
            payload: "".into(),
        },
        SavedKeymap {
            scheme: "iris".into(),
            payload: "x".repeat(KEYMAP_MAX_BYTES + 1),
        },
    ] {
        assert!(bad.validate().is_err());
    }
    let map = SavedKeymap {
        scheme: "mpv".into(),
        payload: r#"{"overrides":{}}"#.into(),
    };
    map.validate().unwrap();
    let mut km = DeviceFile::keymap(&profile).unwrap();
    assert_eq!(km.read::<SavedKeymap>().unwrap(), None);
    km.commit(&map).unwrap();
    assert_eq!(
        DeviceFile::keymap(&profile)
            .unwrap()
            .read::<SavedKeymap>()
            .unwrap(),
        Some(map)
    );

    let presets = SavedPresets {
        payload: r#"{"presets":[]}"#.into(),
    };
    presets.validate().unwrap();
    let mut pf = DeviceFile::presets(&profile).unwrap();
    assert_eq!(pf.read::<SavedPresets>().unwrap(), None);
    pf.commit(&presets).unwrap();
    assert_eq!(
        DeviceFile::presets(&profile)
            .unwrap()
            .read::<SavedPresets>()
            .unwrap(),
        Some(presets)
    );
    let bad_path = profile.root().unwrap().join("keymap.json");
    fs::write(&bad_path, r#"{"scheme":"mpv","payload":"{}","extra":1}"#).unwrap();
    assert!(
        DeviceFile::keymap(&profile)
            .unwrap()
            .read::<SavedKeymap>()
            .is_err()
    );
}
