use super::*;
use iris_data::{Profile, ProfileMode, config::PreferenceCopy};
use std::fs;

const SAVED: &str = "seek_step = 2.5\n[unrecognized]\nopaque = 'unshared-marker'\n";

fn setup(parent: &Path) -> (Profile, PathBuf) {
    let profile = Profile::create(parent, ProfileMode::Normal, false).unwrap();
    fs::write(profile.root().unwrap().join("settings.toml"), SAVED).unwrap();
    let destination = parent.join("selected folder");
    fs::create_dir(&destination).unwrap();
    (profile, destination)
}

fn choice(db: &Database<'_>, token: &CancelToken, en: bool) -> PreferenceBackup {
    let owner = (db.profile_id(), db.session_id());
    let (text, action) = review(db, owner, Topic::Backup, token, en).unwrap();
    let Choice::Backup {
        owner: checked,
        review,
    } = action
    else {
        panic!("expected a backup review")
    };
    assert_eq!(checked, owner);
    assert_eq!(review.omitted(), 1);
    assert!(text.contains(PreferenceBackup::FILE));
    assert!(text.contains(&review.write_bytes().to_string()));
    for private in [
        "seek_step",
        "unshared-marker",
        db.profile().root().unwrap().to_str().unwrap(),
    ] {
        assert!(!text.contains(private));
    }
    review
}

#[test]
fn explicit_location_is_the_only_review_that_shows_paths() {
    for bad in [
        "line\nbreak",
        "bidi\u{202e}name",
        "split\u{2028}name",
        "split\u{2029}name",
    ] {
        assert_eq!(label(Path::new(bad)), Err(Problem::Unreadable));
    }
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = Profile::create(&parent, ProfileMode::Normal, false).unwrap();
    let db = Database::open(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let token = CancelToken::new();
    for en in [true, false] {
        let (text, action) = review(&db, owner, Topic::Location, &token, en).unwrap();
        let Choice::CopyParent {
            owner: checked,
            parent: copy,
        } = action
        else {
            panic!("expected plain path")
        };
        assert_eq!(checked, owner);
        assert_eq!(Path::new(&copy), parent);
        assert!(text.contains(profile.root().unwrap().to_str().unwrap()));
        assert!(text.contains("--profile-dir"));
        assert!(matches!(
            review(&db, owner, Topic::Backup, &token, en),
            Err(Problem::Missing)
        ));
    }
    let settings = profile.root().unwrap().join("settings.toml");
    assert!(!settings.exists());
    fs::write(&settings, "other = 42").unwrap();
    assert!(matches!(
        review(&db, owner, Topic::Backup, &token, false),
        Err(Problem::Missing)
    ));
    fs::write(&settings, "[").unwrap();
    assert!(matches!(
        review(&db, owner, Topic::Backup, &token, false),
        Err(Problem::Unreadable)
    ));
    for stale in [(owner.0 ^ 1, owner.1), (owner.0, owner.1 ^ 1)] {
        assert!(matches!(
            review(&db, stale, Topic::Location, &token, false),
            Err(Problem::Changed)
        ));
    }
    token.cancel();
    assert!(matches!(
        review(&db, owner, Topic::Location, &token, true),
        Err(Problem::Cancelled)
    ));
    assert_eq!(fs::read_to_string(settings).unwrap(), "[");
}

#[test]
fn another_windows_real_edit_invalidates_the_review_without_blocking_the_writer() {
    use crate::profile::{Location, ProfileWorker};
    use futures::executor::block_on;
    use iris_data::config::Change;

    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let (profile, folder) = setup(&parent);
    let id = profile.id();
    Database::open(&profile).unwrap();
    drop(profile);
    let (worker, revision) = block_on(ProfileWorker::start_with(
        Location::Reopen {
            parent: parent.clone(),
            portable: false,
            expected: Some(id),
            inspect: false,
        },
        ProfileMode::Normal,
        |_, config| (config.unwrap().revision(), None),
    ))
    .unwrap();
    let first = worker.client();
    assert!(first.persistent());
    let owner = (first.profile_id(), first.session_id());
    let inspect = || {
        let pending = first
            .submit(|db| choice(db, &CancelToken::new(), true))
            .unwrap();
        block_on(pending.recv()).unwrap()
    };
    let save = |plan| {
        let guard = CancelToken::new();
        let target = Destination::capture(&folder, &guard).unwrap();
        let pending = first
            .submit(move |db| target.save(db, owner, plan, &guard))
            .unwrap();
        block_on(pending.recv()).unwrap()
    };
    let stale = inspect();
    let edit = worker
        .client()
        .edit_preferences(revision, vec![Change::SeekStep(5.5)])
        .unwrap();
    let (_, saved) = block_on(edit.recv()).unwrap().unwrap();
    assert_eq!(saved.seek_step, 5.5);
    assert_eq!(save(stale), Err(Problem::Changed));
    assert_eq!(folder.read_dir().unwrap().count(), 0);
    save(inspect()).unwrap();
    worker.shutdown().unwrap();
    let reopened = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
    let restore = PreferenceCopy::restore(&reopened, &folder).unwrap();
    assert!(restore.already_matches());
    restore.confirm().unwrap();
}

#[test]
fn reviewed_backup_uses_the_offline_format_without_editing_the_profile() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let (profile, folder) = setup(&parent);
    let db = Database::open(&profile).unwrap();
    let before = db.revision().unwrap();
    let owner = (db.profile_id(), db.session_id());
    let token = CancelToken::new();
    let _ = choice(&db, &token, true);
    assert_eq!(folder.read_dir().unwrap().count(), 0);
    let plan = choice(&db, &token, false);
    let length = plan.write_bytes();
    let target = Destination::capture(&folder, &token).unwrap();
    assert_eq!(folder.read_dir().unwrap().count(), 0);
    target.save(&db, owner, plan, &token).unwrap();
    assert_eq!(folder.read_dir().unwrap().count(), 1);
    let bytes = fs::read(folder.join(PreferenceBackup::FILE)).unwrap();
    assert_eq!(bytes.len() as u64, length);
    assert!(
        !std::str::from_utf8(&bytes)
            .unwrap()
            .contains("unshared-marker")
    );
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["payload"]["profile"], owner.0);
    assert_eq!(json["payload"]["preferences"]["seek_step"], 2.5);
    assert_eq!(db.revision().unwrap(), before);
    assert_eq!(
        fs::read_to_string(profile.root().unwrap().join("settings.toml")).unwrap(),
        SAVED
    );
    assert!(matches!(
        Destination::capture(&folder, &token),
        Err(Problem::Destination)
    ));
    drop(db);
    drop(profile);
    let reopened = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
    let restore = PreferenceCopy::restore(&reopened, &folder).unwrap();
    assert!(restore.already_matches());
    restore.confirm().unwrap();
    assert_eq!(
        fs::read_to_string(reopened.root().unwrap().join("settings.toml")).unwrap(),
        SAVED
    );
}

#[test]
fn stale_review_replacement_and_cancellation_never_publish() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let (profile, folder) = setup(&parent);
    let db = Database::open(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let token = CancelToken::new();
    let settings = profile.root().unwrap().join("settings.toml");
    for contents in [
        SAVED,
        "seek_step = 3.5\n[unrecognized]\nopaque = 'unshared-marker'\n",
    ] {
        let plan = choice(&db, &token, false);
        let target = Destination::capture(&folder, &token).unwrap();
        let old = profile.root().unwrap().join("retained");
        fs::rename(&settings, &old).unwrap();
        fs::write(&settings, contents).unwrap();
        assert_eq!(target.save(&db, owner, plan, &token), Err(Problem::Changed));
        fs::remove_file(&settings).unwrap();
        fs::rename(&old, &settings).unwrap();
    }
    let target = Destination::capture(&folder, &token).unwrap();
    assert_eq!(
        target.save(
            &db,
            (owner.0, owner.1 ^ 1),
            choice(&db, &token, false),
            &token
        ),
        Err(Problem::Changed)
    );
    let plan = choice(&db, &token, false);
    let target = Destination::capture(&folder, &token).unwrap();
    token.cancel();
    assert_eq!(
        target.save(&db, owner, plan, &token),
        Err(Problem::Cancelled)
    );
    assert!(matches!(
        Destination::capture(&folder, &token),
        Err(Problem::Cancelled)
    ));
    // Withdraw permission only once the actual private stage exists.
    let plan = PreferenceBackup::review(&profile).unwrap();
    assert_eq!(
        plan.save(&profile, &folder, || folder
            .read_dir()
            .unwrap()
            .next()
            .is_none()),
        Err(DbError::Stale)
    );
    assert_eq!(folder.read_dir().unwrap().count(), 0);
    // Any sibling created after staging wins. Our private stage is cleaned up.
    let other = folder.join("other");
    let plan = PreferenceBackup::review(&profile).unwrap();
    let result = plan.save(&profile, &folder, || {
        if folder.read_dir().unwrap().next().is_some() && !other.exists() {
            fs::write(&other, b"other").unwrap();
        }
        true
    });
    assert_eq!(result, Err(DbError::Stale));
    assert_eq!(fs::read(&other).unwrap(), b"other");
    assert_eq!(folder.read_dir().unwrap().count(), 1);
    fs::remove_file(other).unwrap();
    let plan = PreferenceBackup::review(&profile).unwrap();
    drop(db);
    drop(profile);
    let reopened = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
    assert_eq!(plan.save(&reopened, &folder, || true), Err(DbError::Stale));
    assert_eq!(folder.read_dir().unwrap().count(), 0);
}

#[test]
fn nonempty_replaced_and_in_profile_destinations_are_never_used() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let (profile, folder) = setup(&parent);
    let db = Database::open(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let token = CancelToken::new();
    let save = |target: Destination| target.save(&db, owner, choice(&db, &token, false), &token);
    assert!(matches!(
        Destination::capture(Path::new("relative"), &token),
        Err(Problem::Destination)
    ));
    let inside = profile.root().unwrap().join("empty");
    fs::create_dir(&inside).unwrap();
    assert_eq!(
        save(Destination::capture(&inside, &token).unwrap()),
        Err(Problem::Destination)
    );
    assert_eq!(inside.read_dir().unwrap().count(), 0);
    #[cfg(unix)]
    {
        let target = Destination::capture(&folder, &token).unwrap();
        let original = parent.join("original");
        fs::rename(&folder, &original).unwrap();
        fs::create_dir(&folder).unwrap();
        assert_eq!(save(target), Err(Problem::Changed));
        assert_eq!(original.read_dir().unwrap().count(), 0);
        assert_eq!(folder.read_dir().unwrap().count(), 0);
        let alias = parent.join("alias");
        std::os::unix::fs::symlink(&folder, &alias).unwrap();
        assert!(matches!(
            Destination::capture(&alias, &token),
            Err(Problem::Destination)
        ));
    }
    for name in [".hidden", PreferenceBackup::FILE] {
        let target = Destination::capture(&folder, &token).unwrap();
        let competing = folder.join(name);
        fs::write(&competing, b"keep").unwrap();
        assert!(matches!(
            save(target),
            Err(Problem::Changed | Problem::Destination)
        ));
        assert!(matches!(
            Destination::capture(&folder, &token),
            Err(Problem::Destination)
        ));
        assert_eq!(fs::read(&competing).unwrap(), b"keep");
        assert_eq!(folder.read_dir().unwrap().count(), 1);
        fs::remove_file(competing).unwrap();
    }
}
