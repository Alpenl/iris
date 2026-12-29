use super::*;
use crate::profile::{Location, ProfileWorker};
use futures::executor::block_on;
use iris_app::{
    Action, Player, State,
    resume::{Activity, ContentId, ContentRevision, MediaKey, OpenChoice, ProfileId},
};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn episode(root: &Path, relative: &str) -> (Player, OpenRequest) {
    let mut player = Player::default();
    let request = player.open(root.join(relative)).unwrap();
    (player, request)
}

fn cuts(intro_seconds: u16, outro_seconds: u16) -> FolderSkip {
    FolderSkip {
        intro_seconds,
        outro_seconds,
    }
}

fn scope(client: &ProfileClient, request: &OpenRequest) -> Folder {
    Folder::capture(client, ProfileMode::Normal, request).unwrap()
}

#[test]
fn selected_and_portable_profiles_keep_separate_cuts_and_inspection_never_changes_them() {
    let root = TempDir::new().unwrap();
    let parent = root.path().canonicalize().unwrap();
    let (_, file) = episode(&parent, "series/episode.mkv");
    let start = |location: Location| {
        let (worker, ()) = block_on(ProfileWorker::start_with(
            location,
            ProfileMode::Normal,
            |_, _| ((), None),
        ))
        .unwrap();
        worker
    };
    let mut profiles = vec![];
    for (portable, chosen) in [(false, cuts(17, 8)), (true, cuts(9, 12))] {
        let worker = start(Location::Create {
            parent: parent.clone(),
            portable,
        });
        let client = worker.client();
        let snapshot = block_on(scope(&client, &file).read(&client)).unwrap();
        assert_eq!(snapshot.rule, FolderSkip::default());
        let write = snapshot.write(&client, chosen).unwrap();
        block_on(write.recv()).unwrap().unwrap();
        profiles.push((portable, chosen, client.profile_id()));
        worker.shutdown().unwrap();
    }
    for (portable, chosen, profile) in profiles {
        for inspect in [true, false] {
            let worker = start(Location::Reopen {
                parent: parent.clone(),
                portable,
                expected: Some(profile),
                inspect,
            });
            let client = worker.client();
            let snapshot = block_on(scope(&client, &file).read(&client)).unwrap();
            assert_eq!(snapshot.rule, chosen);
            if inspect {
                let denied = snapshot.write(&client, FolderSkip::default()).unwrap();
                assert_eq!(block_on(denied.recv()).unwrap(), Err(DbError::ReadOnly));
            }
            worker.shutdown().unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn paths_with_the_same_lossy_title_still_have_distinct_keys() {
    use std::os::unix::ffi::OsStrExt;
    let a = Path::new(std::ffi::OsStr::from_bytes(b"/show/season-\xfe"));
    let b = Path::new(std::ffi::OsStr::from_bytes(b"/show/season-\xff"));
    assert_eq!(a.to_string_lossy(), b.to_string_lossy());
    assert_ne!(directory_id(7, a), directory_id(7, b));
    assert_ne!(directory_id(7, a), directory_id(9, a));
}

#[test]
fn exact_directory_revision_survives_restart_and_clearing_rejects_a_stale_confirm() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let (_, a) = episode(root.path(), "series/season/one.mkv");
        let (_, b) = episode(root.path(), "series/season/two.mp4");
        let folder = scope(&client, &a);
        assert_eq!(folder, scope(&client, &b));
        for path in [
            "other/season/one.mkv",
            "series/season/extras/one.mkv",
            "series/one.mkv",
        ] {
            let (_, other) = episode(root.path(), path);
            assert_ne!(folder, scope(&client, &other));
        }
        for mode in [ProfileMode::Private, ProfileMode::Safe] {
            assert!(Folder::capture(&client, mode, &a).is_none());
        }
        for path in [
            "../season/episode.mp4",
            "season/cover.png",
            "season/package.irisplugin",
        ] {
            let (_, file) = episode(root.path(), path);
            assert!(Folder::capture(&client, ProfileMode::Normal, &file).is_none());
        }
        let (_, relative) = episode(Path::new("."), "season/episode.mp4");
        assert!(Folder::capture(&client, ProfileMode::Normal, &relative).is_none());
        let empty = folder.read(&client).await.unwrap();
        assert_eq!(empty.rule, FolderSkip::default());
        let saved = empty
            .write(&client, cuts(25, 12))
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved, scope(&client, &b).read(&client).await.unwrap());
        assert_eq!(
            empty
                .write(&client, cuts(2, 5))
                .unwrap()
                .recv()
                .await
                .unwrap(),
            Err(DbError::Conflict)
        );
        let (_, unrelated) = episode(root.path(), "other/season/one.mkv");
        let other = scope(&client, &unrelated).read(&client).await.unwrap();
        assert_eq!(other.rule, FolderSkip::default());
        assert_eq!(saved.lookup(unrelated.path().parent().unwrap()), None);
        assert!(!folder.key().contains("season"));
        worker.shutdown().unwrap();

        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        assert!(saved.write(&client, FolderSkip::default()).is_err());
        let reopened = scope(&client, &b).read(&client).await.unwrap();
        assert_eq!(reopened.rule, cuts(25, 12));
        let cleared = reopened
            .write(&client, FolderSkip::default())
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            reopened
                .write(&client, cuts(15, 2))
                .unwrap()
                .recv()
                .await
                .unwrap(),
            Err(DbError::Conflict)
        );
        assert_eq!(scope(&client, &a).read(&client).await.unwrap(), cleared);
        assert_eq!(cleared.rule, FolderSkip::default());
        worker.shutdown().unwrap();
    });
}

#[test]
fn unknown_or_misbound_rule_is_never_treated_as_an_empty_directory() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let (_, a) = episode(root.path(), "one/a.mkv");
        let (_, b) = episode(root.path(), "two/a.mkv");
        let folder = scope(&client, &a);
        let saved = folder.read(&client).await.unwrap();
        let other = scope(&client, &b);
        let mut invalid = folder.encode(cuts(6, 4));
        invalid.push(1);
        client
            .submit(move |db| {
                db.commit(
                    db.session_id(),
                    &[
                        Change {
                            collection: Collection::Progress,
                            key: &folder.key(),
                            expected: None,
                            value: &invalid,
                        },
                        Change {
                            collection: Collection::Progress,
                            key: &other.key(),
                            expected: None,
                            value: &folder.encode(cuts(6, 4)),
                        },
                    ],
                )
                .unwrap();
            })
            .unwrap()
            .recv()
            .await
            .unwrap();
        for candidate in [folder, other] {
            assert_eq!(candidate.read(&client).await, Err(DbError::Corrupt));
        }
        assert!(
            saved
                .write(&client, cuts(9, 8))
                .unwrap()
                .recv()
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(folder.read(&client).await, Err(DbError::Corrupt));
        worker.shutdown().unwrap();
    });
}

#[test]
fn directory_open_uses_the_later_valid_resume_point_and_never_seeks_back() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let mut history = crate::progress::History::new(client.clone());
        let mut snapshot = scope(&client, &episode(root.path(), "series/one.mkv").1)
            .read(&client)
            .await
            .unwrap();
        snapshot = snapshot
            .write(&client, cuts(25, 10))
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
        let media = MediaKey {
            profile: ProfileId(client.profile_id()),
            content: ContentId(7),
            revision: ContentRevision(9),
        };
        let now = Instant::now();
        for (actual, expected) in [(0, Some(25)), (0, Some(70)), (90, None)] {
            let (mut player, request) = episode(root.path(), "series/two.mkv");
            let target = history
                .target(ProfileMode::Normal, media, request.id())
                .unwrap();
            let mut track = history
                .begin(
                    &player,
                    target,
                    &request,
                    OpenChoice::capture(&request),
                    |parent| snapshot.lookup(parent),
                )
                .unwrap()
                .await
                .unwrap();
            let state = |p| State {
                duration: Some(Duration::from_secs(200)),
                position: Duration::from_secs(p),
                can_step_frames: true,
                ..State::default()
            };
            player.observe(target.load, state(actual));
            let mut sent = None;
            assert!(
                track
                    .observe(&mut player, target, Activity::Playback, now, |command| {
                        sent = Some(command);
                        true
                    })
                    .is_none()
            );
            assert_eq!(
                sent.map(|command| command.action()),
                expected.map(|v| Action::Seek(Duration::from_secs(v)))
            );
            if let Some(command) = sent {
                track.receipt(&player, target, command, true);
            }
            let seek = player
                .command(Action::Seek(Duration::from_secs(70)))
                .unwrap();
            track.submitted(&player, target, seek, Some(iris_app::resume::Control::Seek));
            player.observe(target.load, state(70));
            track.receipt(&player, target, seek, true);
            if let Some(write) = track.observe(&mut player, target, Activity::Playback, now, |_| {
                panic!("reapplied the opening")
            }) {
                write.await.unwrap();
            }
            assert_eq!(
                track.progress(&player, target).unwrap().position,
                Duration::from_secs(70)
            );
            drop(track);
        }
        drop(history);
        worker.shutdown().unwrap();
    });
}
