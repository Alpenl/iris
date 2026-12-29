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
        .env("TMPDIR", root.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        output.stderr,
        b"iris-next-dev: no Wayland or X11 display available\n"
    );
    assert_eq!(root.path().read_dir().unwrap().count(), 0);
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
