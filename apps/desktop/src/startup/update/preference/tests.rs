use super::*;
use crate::startup::update::command::{Command, parse};
use iris_base::fs_util::FileStamp;
use iris_data::config::Config;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn initialize(parent: &Path) -> PathBuf {
    let profile = Profile::create(parent, ProfileMode::Normal, false).unwrap();
    profile.root().unwrap().to_owned()
}

fn request(
    parent: &Path,
    choice: Option<&str>,
    answer: impl FnOnce(&str, &str) -> Result<bool>,
) -> Result<String> {
    let mut args = vec![OsString::from("--profile-dir"), parent.into()];
    if let Some(value) = choice {
        args.extend(["--update-policy", value].map(OsString::from));
    } else {
        args.push("--update-status".into());
    }
    let Command::Profile { selector, selected } = parse(&args).unwrap().unwrap() else {
        panic!("expected explicit profile command")
    };
    session(selector, selected, answer)
}

fn approve(preview: &str, code: &str) -> Result<bool> {
    assert!(preview.contains("preference-only") && preview.contains("update-source=unavailable"));
    assert!(preview.contains("download=stopped") && preview.contains("install=blocked"));
    assert!(!preview.contains("://") && !preview.contains("latest"));
    assert_eq!(code.len(), 64);
    maintenance::confirmed(format!("confirm {code}\n").as_bytes(), code)
}

fn unexpected(_: &str, _: &str) -> Result<bool> {
    panic!("no confirmation expected")
}

#[test]
fn all_three_choices_survive_reopen_and_never_grant_a_transfer() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    let root = initialize(&parent);
    let path = root.join("update-policy");
    let startup = root.join("startup-attempts");
    fs::write(&startup, b"2").unwrap();
    let before = FileStamp::read(&startup).unwrap();
    let default = request(&parent, None, unexpected).unwrap();
    assert!(default.contains("user-policy=notify policy-source=default"));
    assert!(!path.exists());
    for value in ["disabled", "pre-download", "notify"] {
        let result = request(&parent, Some(value), |preview, code| {
            assert!(preview.contains(&format!("selected-policy={value}")));
            approve(preview, code)
        })
        .unwrap();
        assert!(result.contains("offline saved"));
        let stamp = FileStamp::read(&path).unwrap();
        let status = request(&parent, None, unexpected).unwrap();
        for output in [result, status] {
            assert!(output.contains(&format!("user-policy={value} policy-source=profile")));
            assert!(output.contains(
                "automatic-check=stopped check-now=stopped download=stopped install=blocked"
            ));
            assert!(!output.contains(parent.to_string_lossy().as_ref()));
        }
        assert_eq!(fs::read(&path).unwrap(), value.as_bytes());
        assert!(
            request(&parent, Some(value), unexpected)
                .unwrap()
                .contains("unchanged")
        );
        assert_eq!(FileStamp::read(&path).unwrap(), stamp);
    }
    assert_eq!(FileStamp::read(&startup).unwrap(), before);
    for other in [
        "settings.toml",
        "works",
        "library.sqlite3",
        "preferences.backup.json",
    ] {
        assert!(!root.join(other).exists());
    }
}

#[test]
fn cancel_eof_and_old_or_incomplete_confirmation_never_create_the_preference() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    let root = initialize(&parent);
    let mut old = String::new();
    let first = request(&parent, Some("pre-download"), |_, code| {
        old = code.to_owned();
        assert_eq!(request(&parent, None, unexpected), Err(BUSY));
        maintenance::confirmed(&b"cancel\r\n"[..], code)
    })
    .unwrap();
    assert!(first.contains("cancelled"));
    assert!(
        request(&parent, Some("pre-download"), |_, code| {
            assert_ne!(old, code);
            maintenance::confirmed(format!("confirm {old}\n").as_bytes(), code)
        })
        .is_err()
    );
    assert!(
        request(&parent, Some("notify"), |_, code| {
            maintenance::confirmed(format!("confirm {code}").as_bytes(), code)
        })
        .is_err()
    );
    assert!(
        request(&parent, Some("disabled"), |_, code| {
            maintenance::confirmed(&b""[..], code)
        })
        .unwrap()
        .contains("cancelled")
    );
    assert!(!root.join("update-policy").exists());
}

#[test]
fn intervening_creation_and_identical_replacement_require_a_new_review() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    let path = initialize(&parent).join("update-policy");
    for attempt in 0..2 {
        let result = request(&parent, Some("pre-download"), |preview, code| {
            if attempt == 1 {
                fs::rename(&path, parent.join("held")).unwrap();
            }
            fs::write(&path, b"disabled").unwrap();
            approve(preview, code)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"disabled");
        assert!(
            request(&parent, None, unexpected)
                .unwrap()
                .contains("user-policy=disabled")
        );
    }
    assert!(
        request(&parent, Some("notify"), approve)
            .unwrap()
            .contains("offline saved")
    );
}

#[test]
fn no_fallback_after_a_missing_legacy_or_damaged_profile_or_unreadable_choice() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    assert!(request(&parent, Some("notify"), unexpected).is_err());
    assert_eq!(parent.read_dir().unwrap().count(), 0);
    let root = initialize(&parent);
    let path = root.join("update-policy");
    for bytes in [vec![], vec![b'a'; 33], b"future".to_vec(), vec![255]] {
        fs::write(&path, &bytes).unwrap();
        assert_eq!(request(&parent, None, unexpected), Err(DAMAGED));
        assert_eq!(request(&parent, Some("notify"), unexpected), Err(DAMAGED));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::write(&path, b"disabled").unwrap();
    fs::write(root.join("settings.conf"), b"auto_update=on\n").unwrap();
    assert!(request(&parent, Some("notify"), unexpected).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"disabled");
}

#[test]
fn first_preference_import_remains_possible_without_adopting_old_update_settings() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    let root = initialize(&parent);
    request(&parent, Some("disabled"), approve).unwrap();
    let legacy = parent.join("old");
    fs::create_dir(&legacy).unwrap();
    for lock in [".iris-instance.lock", ".iris-profile-restore.lock"] {
        fs::write(legacy.join(lock), []).unwrap();
    }
    fs::write(
        legacy.join("settings.conf"),
        b"seek_step=7\nauto_update=on\n",
    )
    .unwrap();
    {
        let profile = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
        let mut import = iris_data::import::preview(&legacy, &profile).unwrap();
        assert_eq!(import.status(), iris_data::import::Status::Ready);
        assert_eq!(import.omitted(), 1);
        import.confirm(&profile).unwrap();
        assert_eq!(Config::open(&profile).unwrap().preferences().seek_step, 7.);
    }
    assert!(
        !fs::read_to_string(root.join("settings.toml"))
            .unwrap()
            .contains("auto_update")
    );
    assert!(
        request(&parent, None, unexpected)
            .unwrap()
            .contains("user-policy=disabled")
    );
}

#[test]
fn abandoned_staging_file_and_a_changed_profile_never_supply_consent() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    let root = initialize(&parent);
    request(&parent, Some("disabled"), approve).unwrap();
    let abandoned = root.join(".iris.1.2.tmp");
    fs::write(&abandoned, b"pre-download").unwrap();
    assert!(
        request(&parent, None, unexpected)
            .unwrap()
            .contains("user-policy=disabled")
    );
    let identity = root.join("profile.id");
    let result = request(&parent, Some("pre-download"), |preview, code| {
        let saved = parent.join("saved-id");
        fs::rename(&identity, &saved).unwrap();
        fs::copy(&saved, &identity).unwrap();
        approve(preview, code)
    });
    assert!(result.is_err());
    assert_eq!(fs::read(&abandoned).unwrap(), b"pre-download");
    assert_eq!(fs::read(root.join("update-policy")).unwrap(), b"disabled");
}

#[test]
fn restoring_portable_preferences_does_not_replace_device_policy() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    let root = initialize(&parent);
    request(&parent, Some("pre-download"), approve).unwrap();
    {
        let profile = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
        Config::open(&profile).unwrap().backup().unwrap();
        let backup = fs::read_to_string(root.join("preferences.backup.json")).unwrap();
        assert!(!backup.contains("pre-download") && !backup.contains("update-policy"));
    }
    request(&parent, Some("disabled"), approve).unwrap();
    {
        let profile = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
        let mut config = Config::open(&profile).unwrap();
        let preview = config.preview_restore().unwrap();
        config.restore(preview).unwrap();
    }
    assert!(
        request(&parent, None, unexpected)
            .unwrap()
            .contains("user-policy=disabled")
    );
}

#[cfg(unix)]
#[test]
fn linked_preference_cannot_modify_a_work() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    let path = initialize(&parent).join("update-policy");
    let work = parent.join("work");
    fs::write(&work, b"notify").unwrap();
    std::os::unix::fs::symlink(&work, &path).unwrap();
    assert!(request(&parent, Some("disabled"), unexpected).is_err());
    fs::rename(&path, parent.join("link")).unwrap();
    fs::hard_link(&work, &path).unwrap();
    assert!(request(&parent, Some("disabled"), unexpected).is_err());
    assert_eq!(fs::read(&work).unwrap(), b"notify");
}
