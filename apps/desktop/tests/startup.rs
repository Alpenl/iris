use std::{fs, process::Command};

const OVERRIDES: &[&str] = &[
    "IRIS_SETTINGS",
    "IRIS_DATA_DIR",
    "IRIS_TEST_VAULT",
    "IRIS_CONTROL",
];

fn startup(root: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_iris"));
    for name in OVERRIDES {
        command.env_remove(name);
    }
    command
        .arg("--check-startup")
        .env("TMPDIR", root)
        .env("TEMP", root)
        .env("TMP", root);
    command
}

#[test]
fn startup_and_shutdown_use_a_private_namespace_even_with_a_legacy_lock() {
    let base = tempfile::tempdir().unwrap();
    let old_lock = base.path().join("iris.lock");
    fs::write(&old_lock, b"held by installed player").unwrap();
    let _owner = fs::File::open(&old_lock).unwrap();
    let input = base.path().join("private name; #1.mp4");
    fs::write(&input, b"synthetic input, not a decoded frame").unwrap();

    for _ in 0..2 {
        let out = startup(base.path()).arg(&input).output().unwrap();
        assert!(out.status.success());
        assert_eq!(
            out.stdout,
            b"iris-next-dev: startup ok, local input prepared, closed\n"
        );
        assert!(out.stderr.is_empty());
        assert_eq!(fs::read(&old_lock).unwrap(), b"held by installed player");
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 2);
    }
}

#[test]
fn inherited_profile_overrides_are_rejected() {
    let base = tempfile::tempdir().unwrap();
    for name in ["IRIS_SETTINGS", "IRIS_DATA_DIR"] {
        let path = base.path().join("private-profile");
        let out = startup(base.path()).env(name, &path).output().unwrap();
        assert!(!out.status.success(), "{name}");
        assert_eq!(
            out.stderr,
            b"iris-next-dev: conflicting legacy environment\n"
        );
        assert!(!path.exists());
    }
}

#[test]
fn old_control_and_credential_endpoints_are_never_used() {
    let base = tempfile::tempdir().unwrap();
    let out = startup(base.path())
        .env("IRIS_CONTROL", base.path().join("control"))
        .env("IRIS_TEST_VAULT", base.path().join("vault"))
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
}

#[test]
fn a_directory_missing_file_or_address_is_not_a_local_file() {
    let base = tempfile::tempdir().unwrap();
    for path in [
        base.path().to_owned(),
        base.path().join("missing.txt"),
        "https://example.invalid/test".into(),
    ] {
        let out = startup(base.path()).arg(path).output().unwrap();
        assert!(!out.status.success());
        assert_eq!(
            out.stderr,
            b"iris-next-dev: expected a readable local file\n"
        );
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn no_display_is_a_failed_launch_and_releases_the_profile() {
    let root = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_iris"));
    for name in OVERRIDES {
        command.env_remove(name);
    }
    let output = command
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("XDG_CONFIG_HOME", root.path())
        .env("TMPDIR", root.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        output.stderr,
        b"iris-next-dev: no Wayland or X11 display available\n"
    );
    let channel = root.path().join("io.github.alpenl.iris-next.dev");
    let parent = if cfg!(feature = "devtools") {
        channel.join("devtools")
    } else {
        channel
    };
    assert!(parent.join("iris-next/profile.id").is_file());
    assert!(iris_data::Profile::reopen(&parent, iris_data::ProfileMode::Normal, false).is_ok());
    assert_eq!(root.path().read_dir().unwrap().count(), 1);
}

#[cfg(not(feature = "devtools"))]
#[test]
fn ordinary_build_rejects_the_video_probe_before_opening_a_window() {
    let base = tempfile::tempdir().unwrap();
    let clip = base.path().join("probe.y4m");
    fs::write(&clip, b"synthetic").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_iris"));
    for key in OVERRIDES {
        cmd.env_remove(key);
    }
    let output = cmd
        .current_dir(base.path())
        .env("TMPDIR", base.path())
        .env("TMP", base.path())
        .env("TEMP", base.path())
        .arg("--probe-video")
        .arg(&clip)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.starts_with(b"iris-next-dev: usage:"));
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 1);
}

#[test]
fn mixed_batch_routes_every_item_in_order_and_reports_no_private_paths() {
    let base = tempfile::tempdir().unwrap();
    let paths = [
        "private.jpg",
        "private.SRT",
        "private.pdf",
        "private.MKV",
        "private.irisplugin",
        "other.wav",
        "notes.unfamiliar",
        "missing.mp4",
    ]
    .map(|name| base.path().join(name));
    for path in &paths[..7] {
        fs::write(path, b"synthetic").unwrap();
    }
    let out = startup(base.path()).args(&paths).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        concat!(
            "#1 play\n#2 subtitle for #4\n#3 document\n#4 media retained\n",
            "#5 package (not installed)\n#6 media retained\n#7 unknown\n#8 unreadable\n",
            "iris-next-dev: startup ok, local input prepared, closed\n"
        )
    );
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 7);
    assert_eq!(fs::read(&paths[4]).unwrap(), b"synthetic");
}

#[test]
fn command_line_decodes_local_urls_only_before_the_literal_separator() {
    let base = tempfile::tempdir().unwrap();
    let song = base.path().join("猫 #1%.wav");
    let next = base.path().join("--next.mkv");
    for path in [&song, &next] {
        fs::write(path, b"synthetic").unwrap();
    }
    let uri = url::Url::from_file_path(&song).unwrap();
    let out = startup(base.path())
        .current_dir(base.path())
        .args([uri.as_str(), "--", "--next.mkv", uri.as_str()])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        b"#1 play\n#2 media retained\n#3 unreadable\niris-next-dev: startup ok, local input prepared, closed\n"
    );
    assert!(out.stderr.is_empty());
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 2);
}

#[test]
fn refused_inputs_cannot_preempt_a_later_image_or_disclose_paths() {
    let base = tempfile::tempdir().unwrap();
    let fake = base.path().join("private.png");
    let image = base.path().join("actual.jpg");
    fs::write(&fake, b"\xef\xbb\xbf#EXTM3U\nhttps://host/").unwrap();
    fs::write(&image, b"\xff\xd8\xffsynthetic").unwrap();
    let out = startup(base.path())
        .arg("file://remote.invalid/private.mkv")
        .arg(&fake)
        .arg(&image)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        b"#1 unreadable\n#2 unreadable\n#3 play\niris-next-dev: startup ok, local input prepared, closed\n"
    );
    assert!(out.stderr.is_empty());
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 2);
}

#[test]
fn subtitle_probe_distinguishes_a_valid_pair_from_ambiguous_or_invalid_companions() {
    let base = tempfile::tempdir().unwrap();
    let movie = base.path().join("private-title.mp4");
    let track = movie.with_extension("srt");
    let other = movie.with_extension("vtt");
    fs::write(&movie, b"synthetic").unwrap();
    fs::write(&track, b"1\n00:00:00,000 --> 00:00:02,000\nprivate cue\n").unwrap();
    fs::write(
        &other,
        b"WEBVTT\n\n00:00.000 --> 00:02.000\nanother private cue\n",
    )
    .unwrap();
    let report = |paths: &[&std::path::Path]| {
        let result = startup(base.path()).args(paths).output().unwrap();
        assert!(result.status.success());
        assert!(result.stderr.is_empty());
        String::from_utf8(result.stdout).unwrap()
    };
    let ready = "iris-next-dev: startup ok, local input prepared, closed\n";
    assert_eq!(
        report(&[&track, &movie]),
        format!("#1 subtitle for #2\n#2 play\n{ready}")
    );
    assert_eq!(
        report(&[&movie, &track, &other]),
        format!("#1 play\n#2 subtitle (not attached)\n#3 subtitle (not attached)\n{ready}")
    );
    fs::write(&track, b"#EXTM3U\nhttps://host.invalid/private\n").unwrap();
    assert_eq!(
        report(&[&track, &movie]),
        format!("#1 subtitle (not attached)\n#2 play\n{ready}")
    );
    assert_eq!(fs::read(&movie).unwrap(), b"synthetic");
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 3);
}

#[test]
fn a_package_alone_is_never_prepared_as_media() {
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("private.irisplugin");
    fs::write(&path, b"synthetic").unwrap();
    let out = startup(base.path()).arg(&path).output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        b"#1 package (not installed)\niris-next-dev: startup ok, idle, closed\n"
    );
    assert!(out.stderr.is_empty());
    assert_eq!(fs::read_dir(base.path()).unwrap().count(), 1);
}

#[test]
fn safe_mode_keeps_local_media_and_does_not_install_a_package() {
    let root = tempfile::tempdir().unwrap();
    let media = root.path().join("private audio.wav");
    let package = root.path().join("private.irisplugin");
    fs::write(&media, b"synthetic").unwrap();
    fs::write(&package, b"untrusted").unwrap();
    let out = startup(root.path())
        .arg("--safe-mode")
        .arg(&package)
        .arg(&media)
        .env("IRIS_CONTROL", root.path().join("control"))
        .env("IRIS_TEST_VAULT", root.path().join("vault"))
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    assert_eq!(
        out.stdout,
        b"#1 package (not installed)\n#2 play\niris-next-dev: startup ok, safe mode, local input prepared, closed\n"
    );
    assert_eq!(fs::read(package).unwrap(), b"untrusted");
    assert_eq!(root.path().read_dir().unwrap().count(), 2);
}

#[cfg(feature = "devtools")]
#[test]
fn private_launch_reports_no_selection_details_and_cleans_up_after_errors() {
    let root = tempfile::tempdir().unwrap();
    let media = root.path().join("private audio.wav");
    let document = root.path().join("private.pdf");
    fs::write(&media, b"synthetic").unwrap();
    fs::write(&document, b"synthetic").unwrap();
    let out = startup(root.path())
        .arg("--private-window")
        .arg(&document)
        .arg(&media)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    assert_eq!(
        out.stdout,
        b"iris-next-dev: startup ok, private window, local input prepared, closed\n"
    );
    let out = startup(root.path())
        .arg("--private-window")
        .arg(root.path().join("private missing.mp4"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert_eq!(
        out.stderr,
        b"iris-next-dev: expected a readable local file\n"
    );
    assert_eq!(root.path().read_dir().unwrap().count(), 2);
}

#[test]
fn restricted_launch_never_adopts_an_inherited_profile() {
    let root = tempfile::tempdir().unwrap();
    let inherited = root.path().join("foreign-profile");
    fs::write(&inherited, b"unchanged").unwrap();
    for flag in [
        "--safe-mode",
        #[cfg(feature = "devtools")]
        "--private-window",
    ] {
        for key in ["IRIS_SETTINGS", "IRIS_DATA_DIR"] {
            let out = startup(root.path())
                .arg(flag)
                .env(key, &inherited)
                .output()
                .unwrap();
            assert!(!out.status.success());
            assert!(out.stdout.is_empty());
            assert_eq!(
                out.stderr,
                b"iris-next-dev: conflicting legacy environment\n"
            );
        }
    }
    assert_eq!(fs::read(inherited).unwrap(), b"unchanged");
    assert_eq!(root.path().read_dir().unwrap().count(), 1);
}
