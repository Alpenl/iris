use iris_data::{
    Profile, ProfileMode,
    config::{Change, Config, DeviceFile},
};
use std::{fs, path::PathBuf};

fn setup() -> (tempfile::TempDir, Profile, PathBuf) {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let settings = profile.root().unwrap().join("settings.toml");
    (scratch, profile, settings)
}

fn apply(c: &mut Config<'_>, ch: &[Change]) -> iris_data::config::Revision {
    c.commit(c.revision(), ch).unwrap()
}

#[test]
fn independent_edits_merge_but_stale_aba_and_profile_switches_do_not() {
    let (scratch, profile, _) = setup();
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
    let (_scratch, profile, path) = setup();
    let raw = "# note\r\nseek_step = 2.5  # seconds\r\n[future]\r\n'quoted.key' = [0xFF, 0o7]\r\n";
    fs::write(&path, raw).unwrap();
    let mut config = Config::open(&profile).unwrap();
    apply(&mut config, &[Change::SeekStep(1.25)]);
    let expected = raw.replace("2.5", "1.25");
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    apply(&mut config, &[Change::RememberWindowSize(false)]);
    assert!(fs::read_to_string(path).unwrap().ends_with(&expected));
}

#[test]
fn malformed_truncated_and_unrepresentable_input_is_preserved() {
    let (_scratch, profile, path) = setup();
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
    let (_scratch, profile, path) = setup();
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
    use Change::*;
    let (_scratch, profile, path) = setup();
    let (mut first, mut second) = (
        Config::open(&profile).unwrap(),
        Config::open(&profile).unwrap(),
    );
    let revision = first.revision();
    for edits in [
        [RememberWindowSize(false), SeekStep(f64::NAN)],
        [SeekStep(4.), SeekStep(6.)],
        [ResumePlayback(false), OpenWindowSize("500%".into())],
    ] {
        assert!(first.commit(revision, &edits).is_err());
        assert!(!path.exists() && first.revision() == revision);
    }
    first
        .commit(revision, &[SeekStep(10.), ResumePlayback(false)])
        .unwrap();
    assert!(second.commit(second.revision(), &[SeekStep(20.)]).is_err());
    let final_read = Config::open(&profile).unwrap();
    assert_eq!(final_read.preferences().seek_step, 10.);
    assert!(!final_read.preferences().resume_playback);
}

#[test]
fn restore_rechecks_both_files_and_only_replays_known_portable_preferences() {
    let (_scratch, profile, settings) = setup();
    let root = profile.root().unwrap();
    let backup = root.join("preferences.backup.json");
    let future = "[foreign]\nopaque = 'device specific'\n";
    fs::write(&settings, format!("seek_step = 12\n{future}")).unwrap();
    fs::write(root.join("window-layout.json"), b"device geometry").unwrap();
    let mut config = Config::open(&profile).unwrap();
    config.backup().unwrap();
    let backup_text = fs::read_to_string(&backup).unwrap();
    assert!(!backup_text.contains("device") && !backup_text.contains("opaque"));
    let stale = config.preview_restore().unwrap();
    apply(&mut config, &[Change::SeekStep(6.)]);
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
    let (scratch, a, _) = setup();
    let b = Profile::open_portable(scratch.path(), ProfileMode::Normal).unwrap();
    let mut config = Config::open(&a).unwrap();
    apply(&mut config, &[Change::SeekStep(7.)]);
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
    assert!(config.preview_restore().is_err() && config.backup().is_err());
    assert_eq!(fs::read(backup).unwrap(), bad);
}

#[test]
fn window_json_must_be_valid_and_losslessly_decoded_before_publication() {
    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
    struct Geometry {
        width: u32,
    }
    let (_scratch, profile, _) = setup();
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
        assert!(current.read::<Geometry>().is_err() && current.commit(&geometry).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
}

#[cfg(unix)]
#[test]
fn readonly_targets_and_links_are_never_followed_or_replaced() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let (scratch, profile, settings) = setup();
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
    use Change::*;
    let (scratch, profile, _) = setup();
    let mut config = Config::open(&profile).unwrap();
    let rev = config.revision();
    let abs_dir = scratch.path().join("shots").to_string_lossy().into_owned();
    let long_font = "A".repeat(81);
    let mut bad = vec![
        Language("fr".into()),
        StartWindow("maximized".into()),
        OsdPosition("center".into()),
        FullscreenClock("full".into()),
        MonoFont("irf-mono".into()),
        ScreenshotFormat("bmp".into()),
        PhotoDefaultView("width".into()),
        PhotoDblclick("zoom".into()),
        SubLang("jp".into()),
        SubBorder(-0.1),
        SubBorder(10.1),
        SubBorder(f64::NAN),
        SubShadow(10.5),
        SubBgOpacity(101),
        AssOverride("always".into()),
        AudioPassthrough("hdmi".into()),
        AudioGain(-12.5),
        AudioGain(12.5),
        DownmixCenter(13.0),
        DownmixSurround(-13.0),
    ];
    for s in ["", "irf-internal", "IRF-Bold", " Inter", "Bad\nFont"] {
        bad.push(UiFont(s.into()));
    }
    bad.push(UiFont(long_font.clone()));
    for s in ["irf-sub", "Bad\u{2028}Font", &long_font] {
        bad.push(SubFont(s.into()));
    }
    for d in [
        "relative/shots".into(),
        format!("{abs_dir} "),
        format!("{abs_dir}\n"),
    ] {
        bad.push(ScreenshotDir(d));
    }
    for item in &bad {
        assert!(
            config.commit(rev, std::slice::from_ref(item)).is_err(),
            "{item:?}"
        );
        assert_eq!(config.revision(), rev);
    }

    let ok = [
        Language("system".into()),
        StartWindow("default".into()),
        MusicModeFit(true),
        FineTools(true),
        OsdPosition("bottom_center".into()),
        FullscreenClock("hms".into()),
        UiFont("Noto Sans CJK SC".into()),
        MonoFont("JetBrains Mono".into()),
        ScreenshotFormat("webp".into()),
        ScreenshotDir(abs_dir.clone()),
        ScreenshotClipboard(true),
        PhotoDefaultView("actual".into()),
        PhotoDblclick("follow".into()),
        PhotoFilmstrip(false),
        SubLang("zh-Hans".into()),
        SubFont("Source Han Sans".into()),
        SubBorder(2.5),
        SubShadow(1.5),
        SubBgOpacity(60),
        AssOverride("force".into()),
        AudioPitch(false),
        AudioPassthrough("ac3_dts".into()),
        AudioGain(-3.5),
        DownmixNormalize(true),
        DownmixLfe(true),
        DownmixCenter(1.5),
        DownmixSurround(-2.0),
    ];
    let after = config.commit(rev, &ok).unwrap();
    config.backup().unwrap();
    let exp = config.preferences().clone();
    assert_eq!(exp.screenshot_dir, abs_dir);
    assert_eq!((exp.sub_bg_opacity, exp.audio_gain), (60, -3.5));
    assert_eq!(config.preview_restore().unwrap().preferences(), &exp);
    config.commit(after, &[SubFont("".into())]).unwrap();
    assert_eq!(config.preferences().sub_font, "");
    let restored = config.preview_restore().unwrap();
    config.restore(restored).unwrap();
    assert_eq!(Config::open(&profile).unwrap().preferences(), &exp);
}

#[test]
fn secondary_sub_pos_and_saved_keymap_presets_validate_fail_closed() {
    use iris_data::config::{KEYMAP_MAX_BYTES, SavedKeymap, SavedPresets};
    let (_scratch, profile, _) = setup();
    let mut config = Config::open(&profile).unwrap();
    let rev = config.revision();
    assert_eq!(config.preferences().secondary_sub_pos, 0);
    assert!(config.commit(rev, &[Change::SecondarySubPos(151)]).is_err());
    let next = config.commit(rev, &[Change::SecondarySubPos(120)]).unwrap();
    assert_eq!(config.preferences().secondary_sub_pos, 120);
    config.commit(next, &[Change::SecondarySubPos(0)]).unwrap();

    let big = "x".repeat(KEYMAP_MAX_BYTES + 1);
    for (s, p) in [
        ("", "{}"),
        ("bad scheme", "{}"),
        ("iris", ""),
        ("iris", big.as_str()),
    ] {
        let bad_km = SavedKeymap {
            scheme: s.into(),
            payload: p.into(),
        };
        assert!(bad_km.validate().is_err());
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
    let km_path = profile.root().unwrap().join("keymap.json");
    fs::write(km_path, r#"{"scheme":"mpv","payload":"{}","extra":1}"#).unwrap();
    assert!(
        DeviceFile::keymap(&profile)
            .unwrap()
            .read::<SavedKeymap>()
            .is_err()
    );
}

#[test]
fn bom_prefixed_settings_preserve_utf8_bom_when_adding_new_keys() {
    let (_scratch, profile, path) = setup();
    fs::write(&path, "\u{FEFF}seek_step = 8.0\r\n").unwrap();
    let mut config = Config::open(&profile).unwrap();
    assert_eq!(config.preferences().seek_step, 8.0);
    let rev = config.revision();
    config
        .commit(rev, &[Change::ResumePlayback(false)])
        .unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    assert!(raw.starts_with("\u{FEFF}resume_playback = false\r\n"));
    let reopened = Config::open(&profile).unwrap();
    assert!(!reopened.preferences().resume_playback && reopened.preferences().seek_step == 8.0);
}
