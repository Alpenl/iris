use iris_data::{Profile, ProfileMode};
use std::{fs, io::ErrorKind};

#[test]
fn restricted_modes_do_not_even_touch_a_parent_or_legacy_profile() {
    let scratch = tempfile::tempdir().unwrap();
    let absent = scratch.path().join("missing");
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        for parent in [scratch.path(), &absent] {
            assert_eq!(
                Profile::open(parent, mode).err().unwrap().kind(),
                ErrorKind::PermissionDenied
            );
            assert_eq!(
                Profile::open_portable(parent, mode).err().unwrap().kind(),
                ErrorKind::PermissionDenied
            );
        }
    }
    assert_eq!(scratch.path().read_dir().unwrap().count(), 0);
    for name in ["Iris", "portable_data"] {
        let old = scratch.path().join(name);
        fs::create_dir(&old).unwrap();
        fs::write(old.join("settings.conf"), b"legacy").unwrap();
        assert!(Profile::open(&old, ProfileMode::Normal).is_err());
        assert_eq!(old.read_dir().unwrap().count(), 1);
        assert_eq!(fs::read(old.join("settings.conf")).unwrap(), b"legacy");
    }
}

#[test]
fn durable_identity_and_session_ownership_are_separate() {
    let scratch = tempfile::tempdir().unwrap();
    let open = || Profile::open(scratch.path(), ProfileMode::Normal);
    let first = open().unwrap();
    let portable = Profile::open_portable(scratch.path(), ProfileMode::Normal).unwrap();
    assert_ne!(first.root().unwrap(), portable.root().unwrap());
    assert_ne!(first.id(), portable.id());
    assert!(open().is_err());
    let (id, session) = (first.id(), first.session_id());
    drop(first);
    let reopened = open().unwrap();
    assert_eq!(reopened.id(), id);
    assert_ne!(reopened.session_id(), session);
    assert!(reopened.works_dir().unwrap().is_dir());
}

#[test]
fn unmarked_roots_and_damaged_identity_are_preserved() {
    let scratch = tempfile::tempdir().unwrap();
    let foreign = scratch.path().join("iris-next");
    fs::create_dir(&foreign).unwrap();
    let valuable = foreign.join("settings.toml");
    fs::write(&valuable, b"not our data").unwrap();
    assert!(Profile::open(scratch.path(), ProfileMode::Normal).is_err());
    assert_eq!(foreign.read_dir().unwrap().count(), 1);
    assert_eq!(fs::read(&valuable).unwrap(), b"not our data");
    let portable = Profile::open_portable(scratch.path(), ProfileMode::Normal).unwrap();
    let marker = portable.root().unwrap().join("profile.id");
    drop(portable);
    fs::write(&marker, b"iris-next-v1\n0\n").unwrap();
    assert!(Profile::open_portable(scratch.path(), ProfileMode::Normal).is_err());
    assert_eq!(fs::read(marker).unwrap(), b"iris-next-v1\n0\n");
}

#[cfg(unix)]
#[test]
fn links_and_replaced_roots_are_not_trusted() {
    use std::os::unix::fs::symlink;
    let scratch = tempfile::tempdir().unwrap();
    let outside = scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, scratch.path().join("iris-next-portable")).unwrap();
    assert!(Profile::open_portable(scratch.path(), ProfileMode::Normal).is_err());
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let root = profile.root().unwrap().to_owned();
    symlink(&outside, root.join("works")).unwrap();
    assert!(profile.works_dir().is_err());
    fs::rename(&root, scratch.path().join("old")).unwrap();
    symlink(&outside, &root).unwrap();
    assert!(profile.root().is_err());
    assert!(profile.works_dir().is_err());
    assert_eq!(outside.read_dir().unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn replacing_the_owner_lock_or_linking_identity_revokes_access() {
    let scratch = tempfile::tempdir().unwrap();
    let profile = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let root = profile.root().unwrap().to_owned();
    let lock = root.join("profile.lock");
    fs::rename(&lock, root.join("detached")).unwrap();
    fs::write(&lock, b"").unwrap();
    assert!(profile.root().is_err());
    assert!(profile.works_dir().is_err());
    drop(profile);
    fs::hard_link(root.join("profile.id"), scratch.path().join("copy")).unwrap();
    assert!(Profile::open(scratch.path(), ProfileMode::Normal).is_err());
}

#[cfg(unix)]
#[test]
fn a_user_directory_named_iris_is_not_implicitly_the_old_profile() {
    let scratch = tempfile::tempdir().unwrap();
    let selected = scratch
        .path()
        .join("Users/iris/Library/Application Support");
    fs::create_dir_all(&selected).unwrap();
    let next = Profile::open(&selected, ProfileMode::Normal).unwrap();
    assert_eq!(
        next.root().unwrap(),
        selected.canonicalize().unwrap().join("iris-next")
    );
    assert!(!selected.join("Iris").exists());
}

#[test]
fn an_old_profile_redirected_inside_the_next_location_is_not_adopted() {
    let scratch = tempfile::tempdir().unwrap();
    let owner = Profile::open(scratch.path(), ProfileMode::Normal).unwrap();
    let old = owner.root().unwrap().join("settings.conf");
    drop(owner);
    fs::write(&old, b"legacy").unwrap();
    assert!(Profile::open(scratch.path(), ProfileMode::Normal).is_err());
    assert_eq!(fs::read(old).unwrap(), b"legacy");
    assert!(!scratch.path().join("iris-next-portable").exists());
}

#[test]
fn legacy_locks_and_unfinished_transactions_alone_block_a_new_profile() {
    for marker in [
        ".iris-instance.lock",
        ".iris-profile-restore.lock",
        ".iris-profile-restore",
        ".iris-portable-import",
    ] {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join(marker);
        fs::write(&path, b"").unwrap();
        assert!(Profile::open(scratch.path(), ProfileMode::Normal).is_err());
        assert!(!scratch.path().join("iris-next").exists());
        assert_eq!(fs::read(path).unwrap(), b"");
    }
}
