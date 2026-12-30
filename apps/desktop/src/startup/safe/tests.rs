use super::*;
use crate::startup::parse_with_profile;
use std::{ffi::OsString, fs, path::Path};

fn scope(parent: &Path, action: Option<&str>) -> Scope {
    let args = [
        OsString::from("--profile-dir"),
        parent.as_os_str().to_owned(),
    ];
    let (launch, request) =
        parse_with_profile(args.into_iter().chain(action.map(OsString::from))).unwrap();
    Scope::acquire(launch.mode)
        .unwrap()
        .select(request, &[])
        .unwrap()
}

fn inspect(parent: &Path) -> Review {
    Review::inspect_with(scope(parent, None), || false).unwrap()
}

fn interrupted(parent: &Path) {
    let review = inspect(parent);
    assert_eq!(review.offer(), None);
    let start = review.choose(Choice::Automatic).unwrap().unwrap();
    assert!(start.reserved.is_some());
    // Release the writer without any window acknowledgement. Finishing the
    // temporary scope alone is not proof of a usable ordinary window.
    start.scope.finish().unwrap();
}

#[test]
fn only_a_successful_ordinary_window_resets_its_own_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    for parent in [&root, &other] {
        Profile::create(parent, ProfileMode::Normal, false).unwrap();
    }
    interrupted(&root);
    interrupted(&root);
    let review = inspect(&root);
    assert_eq!(review.offer(), Some(Offer::Repeated));
    assert_eq!(
        Review::inspect_with(scope(&root, None), || false).err(),
        Some("selected profile already in use")
    );
    assert_eq!(inspect(&other).offer(), None);
    assert!(review.choose(Choice::Automatic).is_err());
    assert!(inspect(&root).choose(Choice::Cancel).unwrap().is_none());
    let safe = inspect(&root).choose(Choice::Safe).unwrap().unwrap();
    assert_eq!(safe.scope.mode, Mode::Safe);
    assert!(safe.scope.profile_parent().is_none());
    assert!(safe.reserved.is_none());
    safe.scope.finish().unwrap();
    let retry = inspect(&root);
    assert_eq!(retry.offer(), Some(Offer::Repeated));
    let start = retry.choose(Choice::Normal).unwrap().unwrap();
    let (profile, acknowledgement) = start.reserved.unwrap();
    acknowledgement.ready(&profile).unwrap();
    drop(profile);
    start.scope.finish().unwrap();
    interrupted(&root);
    assert_eq!(inspect(&root).offer(), None);
}

#[test]
fn maintenance_and_restricted_windows_neither_count_nor_reset() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    Profile::create(&root, ProfileMode::Normal, false).unwrap();
    interrupted(&root);
    for scope in [
        scope(&root, Some("--init-profile")),
        scope(&root, Some("--verify-profile")),
        Scope::acquire(Mode::Safe).unwrap(),
        Scope::acquire(Mode::Private).unwrap(),
        #[cfg(feature = "devtools")]
        Scope::acquire(Mode::Probe).unwrap(),
    ] {
        let mode = scope.mode;
        let review = Review::inspect_with(scope, || false).unwrap();
        assert_eq!(review.offer(), None);
        let start = review.choose(Choice::Automatic).unwrap().unwrap();
        assert!(start.reserved.is_none());
        assert_eq!(start.scope.mode, mode);
        start.scope.finish().unwrap();
    }
    interrupted(&root);
    assert_eq!(inspect(&root).offer(), Some(Offer::Repeated));
}

#[test]
fn a_late_acknowledgement_cannot_clear_a_new_writer_even_in_the_same_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    Profile::create(&root, ProfileMode::Normal, false).unwrap();
    let start = inspect(&root).choose(Choice::Automatic).unwrap().unwrap();
    let (writer, stale) = start.reserved.unwrap();
    drop(writer);
    start.scope.finish().unwrap();
    let second = inspect(&root).choose(Choice::Automatic).unwrap().unwrap();
    let (writer, _) = second.reserved.unwrap();
    assert!(stale.ready(&writer).is_err());
    drop(writer);
    second.scope.finish().unwrap();
    assert_eq!(inspect(&root).offer(), Some(Offer::Repeated));
}

#[test]
fn a_changed_or_invalid_marker_is_preserved_and_only_safe_or_cancel_is_available() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    Profile::create(&root, ProfileMode::Normal, false).unwrap();
    let marker = root.join("iris-next/startup-attempts");
    let start = inspect(&root).choose(Choice::Automatic).unwrap().unwrap();
    let (writer, acknowledgement) = start.reserved.unwrap();
    let changed = b"keep the original";
    fs::write(&marker, changed).unwrap();
    assert!(acknowledgement.ready(&writer).is_err());
    drop(writer);
    start.scope.finish().unwrap();
    assert_eq!(inspect(&root).offer(), Some(Offer::Unreadable));
    assert!(inspect(&root).choose(Choice::Normal).is_err());
    assert!(inspect(&root).choose(Choice::Automatic).is_err());
    let safe = inspect(&root).choose(Choice::Safe).unwrap().unwrap();
    assert_eq!(safe.scope.mode, Mode::Safe);
    safe.scope.finish().unwrap();
    assert_eq!(fs::read(&marker).unwrap(), changed);
}

#[test]
fn a_legacy_marker_or_unmarked_directory_is_not_a_startup_record() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(Review::inspect_with(scope(&root, None), || false).is_err());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    Profile::create(&root, ProfileMode::Normal, false).unwrap();
    let old = root.join("startup-health.json");
    fs::write(&old, b"legacy").unwrap();
    assert!(Review::inspect_with(scope(&root, None), || false).is_err());
    assert!(!root.join("iris-next/startup-attempts").exists());
    assert_eq!(fs::read(old).unwrap(), b"legacy");
}

#[test]
fn shift_precedes_even_a_busy_profile_but_never_overrides_an_explicit_mode_or_command() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let owner = Profile::create(&root, ProfileMode::Normal, false).unwrap();
    for scope in [scope(&root, None), Scope::acquire(Mode::Normal).unwrap()] {
        let start = Review::inspect_with(scope, || true)
            .unwrap()
            .choose(Choice::Automatic)
            .unwrap()
            .unwrap();
        assert_eq!(start.scope.mode, Mode::Safe);
        assert!(start.reserved.is_none());
        assert!(start.scope.profile_parent().is_none());
        start.scope.finish().unwrap();
    }
    for scope in [
        scope(&root, Some("--verify-profile")),
        Scope::acquire(Mode::Private).unwrap(),
        Scope::acquire(Mode::Safe).unwrap(),
        #[cfg(feature = "devtools")]
        Scope::acquire(Mode::Probe).unwrap(),
    ] {
        let mode = scope.mode;
        let start = Review::inspect_with(scope, || panic!("must not sample Shift"))
            .unwrap()
            .choose(Choice::Automatic)
            .unwrap()
            .unwrap();
        assert_eq!(start.scope.mode, mode);
        start.scope.finish().unwrap();
    }
    assert!(!owner.root().unwrap().join("startup-attempts").exists());
}

#[cfg(unix)]
#[test]
fn links_to_other_records_never_become_startup_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    Profile::create(&root, ProfileMode::Normal, false).unwrap();
    let target = root.join("foreign");
    let marker = root.join("iris-next/startup-attempts");
    let value = b"iris-next-start-v1\n0\n";
    fs::write(&target, value).unwrap();
    std::os::unix::fs::symlink(&target, &marker).unwrap();
    assert_eq!(inspect(&root).offer(), Some(Offer::Unreadable));
    assert!(inspect(&root).choose(Choice::Automatic).is_err());
    fs::remove_file(&marker).unwrap();
    fs::hard_link(&target, &marker).unwrap();
    assert_eq!(inspect(&root).offer(), Some(Offer::Unreadable));
    assert!(inspect(&root).choose(Choice::Normal).is_err());
    assert_eq!(fs::read(&target).unwrap(), value);
}

#[test]
fn only_a_busy_owner_can_receive_an_open_and_the_second_process_never_records_an_attempt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    Profile::create(&root, ProfileMode::Normal, false).unwrap();
    interrupted(&root);
    let primary = Review::inspect_open(
        scope(&root, None),
        || false,
        || unreachable!(),
        |_| panic!("unlocked"),
    )
    .unwrap()
    .unwrap();
    let delivered = Review::inspect_open(
        scope(&root, None),
        || false,
        || unreachable!(),
        |_| Some(Ok(())),
    )
    .unwrap();
    assert!(delivered.is_none());
    assert_eq!(
        Review::inspect_open(
            scope(&root, None),
            || false,
            || unreachable!(),
            |_| Some(Err("no receipt"))
        )
        .err(),
        Some("no receipt")
    );
    let safe = Review::inspect_open(
        scope(&root, None),
        || true,
        || unreachable!(),
        |_| panic!("safe mode"),
    )
    .unwrap()
    .unwrap();
    safe.choose(Choice::Cancel).unwrap();
    primary.choose(Choice::Cancel).unwrap();
    let next = inspect(&root);
    assert!(next.offer().is_none());
    next.choose(Choice::Cancel).unwrap();
    interrupted(&root);
    assert_eq!(inspect(&root).offer(), Some(Offer::Repeated));
}

#[test]
fn default_failures_use_the_same_record_and_safe_repair_keeps_the_lease_separate() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap().join("Next");
    let review = || Review::inspect_in(Scope::acquire(Mode::Normal).unwrap(), &parent).unwrap();
    for first in [true, false] {
        let start = review().choose(Choice::Automatic).unwrap().unwrap();
        assert_eq!(start.reserved.unwrap().1.initialize, first);
        start.scope.finish().unwrap();
    }
    let failed = review();
    assert_eq!(failed.offer(), Some(Offer::Repeated));
    let safe = failed.choose(Choice::Safe).unwrap().unwrap();
    assert!(safe.scope.profile_parent().is_none());
    let target = safe.scope.repair.as_ref().unwrap();
    let owner = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
    let id = owner.id();
    assert!(target.acquire().is_err());
    drop(owner);
    assert_eq!(target.acquire().unwrap().id(), id);
    assert_eq!(review().offer(), Some(Offer::Repeated));
    fs::rename(parent.join("iris-next"), parent.join("first")).unwrap();
    Profile::create(&parent, ProfileMode::Normal, false).unwrap();
    assert!(target.acquire().is_err());
    safe.scope.finish().unwrap();
}

#[test]
fn damaged_or_aliased_defaults_are_never_adopted_or_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let file = root.join("Next");
    fs::write(&file, b"preserve").unwrap();
    let inspect = |p: &Path| Review::inspect_in(Scope::acquire(Mode::Normal).unwrap(), p);
    assert!(inspect(&file).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"preserve");
    let profile = root.join("iris-next");
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("work"), b"preserve").unwrap();
    assert!(inspect(&root).is_err());
    assert_eq!(fs::read_dir(&profile).unwrap().count(), 1);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&root, root.join("alias")).unwrap();
        assert!(inspect(&root.join("alias/new")).is_err());
        assert!(!root.join("new").exists());
    }
}
