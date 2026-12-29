use super::*;
use iris_base::{fs_util::FileStamp, text::hex_encode};
use iris_data::{Profile, ProfileMode};
use std::fs;

const PRIVATE: &str = "https://example.invalid/personal-marker";

fn setup(parent: &Path) -> Profile {
    let profile = Profile::create(parent, ProfileMode::Normal, false).unwrap();
    Database::open(&profile).unwrap();
    let old = parent.join("private-folder");
    fs::create_dir(&old).unwrap();
    for lock in [
        ".iris-instance.lock",
        ".iris-profile-restore.lock",
        "records.lock",
        "queue.lock",
    ] {
        fs::write(old.join(lock), []).unwrap();
    }
    fs::write(
        old.join("settings.conf"),
        "seek_step=2.5\ntelemetry_enabled=true\n",
    )
    .unwrap();
    let line = format!("{}\t1\t42.500\t120.000\n", hex_encode(PRIVATE.as_bytes()));
    fs::write(old.join("records.tsv"), line).unwrap();
    let queue = format!(
        r#"{{"version":1,"order":"sequential","items":[{{"uri":"{PRIVATE}","title":"private-title","kind":"video"}}]}}"#
    );
    fs::write(old.join("queue.json"), queue).unwrap();
    profile
}

#[test]
fn selected_previews_only_return_summaries_on_a_read_only_library() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let db = Database::open_read_only(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let old = parent.join("private-folder");
    let root = profile.root().unwrap();
    let stamp = || {
        [
            root.join("library.sqlite3"),
            old.join("settings.conf"),
            old.join("queue.json"),
            old.join("records.tsv"),
        ]
        .map(|path| FileStamp::read(&path).unwrap().unwrap())
    };
    let before = stamp();
    let revision = db.revision().unwrap();
    for (topic, zh, en) in [
        (Topic::Preferences, "另有 1 项不会迁入", "Omitted entries 1"),
        (Topic::Favorites, "1 · 非本地来源", "1 · Non-local source"),
        (Topic::Queue, "1 · 非本地来源", "1 · Non-local source"),
    ] {
        for (english, phrase) in [(false, zh), (true, en)] {
            let text = read(&db, owner, &old, topic, &CancelToken::new(), english).unwrap();
            assert!(text.contains(phrase), "{text}");
            assert!(!text.contains("Add folder") && !text.contains("“添加目录”"));
            for private in [
                "private-",
                "personal-marker",
                "telemetry",
                "seek_step",
                "confirm=",
                "example.invalid",
                &hex_encode(PRIVATE.as_bytes()),
            ] {
                assert!(!text.contains(private));
            }
        }
    }
    assert_eq!(db.revision().unwrap(), revision);
    assert_eq!(stamp(), before);
    assert_eq!(old.read_dir().unwrap().count(), 7);
    assert!(!root.join("works").exists());
    assert!(!root.join("settings.toml").exists());
}

#[test]
fn stale_owners_cancellation_and_unsafe_sources_stop_before_display() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let profile = setup(&parent);
    let db = Database::open_current(&profile).unwrap();
    let owner = (db.profile_id(), db.session_id());
    let old = parent.join("private-folder");
    let token = CancelToken::new();
    let run = |path: &Path| read(&db, owner, path, Topic::Queue, &token, false);
    for path in [
        Path::new("private-folder"),
        &parent,
        profile.root().unwrap(),
    ] {
        assert_eq!(run(path), Err(Issue::Folder));
    }
    for stale in [(owner.0 ^ 1, owner.1), (owner.0, owner.1 ^ 1)] {
        assert_eq!(
            read(&db, stale, &old, Topic::Queue, &token, false),
            Err(Issue::Changed)
        );
    }
    for guide in [
        Topic::Import,
        Topic::Recovery,
        Topic::Location,
        Topic::Backup,
    ] {
        assert_eq!(
            read(&db, owner, &old, guide, &token, false),
            Err(Issue::Folder)
        );
    }
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(old.join("queue.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert_eq!(run(&old), Err(Issue::Busy));
    drop(lock);
    fs::write(old.join("queue.json"), b"{broken").unwrap();
    assert_eq!(run(&old), Err(Issue::Invalid));
    fs::write(old.join(".iris-profile-restore"), []).unwrap();
    assert_eq!(run(&old), Err(Issue::Unfinished));
    token.cancel();
    assert_eq!(run(&old), Err(Issue::Cancelled));
    assert_eq!(fs::read(old.join("queue.json")).unwrap(), b"{broken");
}

#[test]
fn long_lists_bound_the_visible_positions_and_explain_how_to_inspect_the_rest() {
    let report = Report {
        status: Status::Conflict,
        items: 21,
        source_bytes: 1000,
        unmatched: (1..=21)
            .map(|row| media::Unmatched {
                row,
                reason: UnmatchedReason::NotIndexed,
            })
            .collect(),
        offline: 0,
        duplicates: 0,
    };
    let text = media_summary(report, false);
    assert!(text.contains("未匹配 21 项"));
    assert!(text.contains("\n20 · 未登记"));
    assert!(!text.contains("\n21 · 未登记"));
    assert!(text.contains("--explain"));
    assert!(text.contains("添加目录"));
}
