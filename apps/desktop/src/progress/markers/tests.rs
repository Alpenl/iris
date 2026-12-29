use super::*;
use crate::{profile::ProfileWorker, progress::History};
use futures::executor::block_on;
use iris_app::State;
use iris_data::{ProfileMode, library::AuthorizedFile};
use tempfile::TempDir;

#[test]
fn real_profile_marker_cas_survives_restart_and_never_overwrites_a_different_cut() {
    let parent = TempDir::new().unwrap();
    let directory = TempDir::new().unwrap();
    let path = directory.path().canonicalize().unwrap().join("markers.mkv");
    std::fs::write(&path, b"sample index entry").unwrap();
    block_on(async {
        let mut previous = None;
        for pass in 0..=1 {
            let worker = ProfileWorker::start(parent.path().into(), ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            let location = path.clone();
            let media = client
                .submit(move |db| {
                    let dir = location.parent().unwrap();
                    let mut index = LibraryIndex::open(db).unwrap();
                    if pass == 0 {
                        let file = AuthorizedFile {
                            path: location.clone(),
                            captured: None,
                        };
                        let scan = index.revision().scan(dir, [Ok(file)]).unwrap();
                        index.publish(db, scan).unwrap();
                    }
                    index.local_files(dir).next().unwrap().0
                })
                .unwrap()
                .recv()
                .await
                .unwrap();
            let mut history = History::new(client.clone());
            let mut player = Player::default();
            let open = player.open(path.clone()).unwrap();
            let target = history
                .target(ProfileMode::Normal, media, open.id())
                .unwrap();
            let tracking = if pass == 0 {
                None
            } else {
                Some(
                    history
                        .begin(&player, target, &open, None, |_| None)
                        .unwrap()
                        .await
                        .unwrap(),
                )
            };
            let tracker = Access {
                client: &client,
                tracking: tracking.as_ref(),
            };
            let state = State {
                duration: Some(Duration::from_secs(60)),
                position: Duration::from_millis(7810),
                can_step_frames: true,
                ..State::default()
            };
            assert!(player.observe(target.load, state));
            let row = tracker
                .load_markers(&player, target)
                .unwrap()
                .await
                .unwrap();
            let parsed = row.decode(target, &player).unwrap();
            assert_eq!(parsed.items().len(), pass);
            if pass == 0 {
                let written = tracker
                    .add_marker(&player, target, &row)
                    .unwrap()
                    .await
                    .unwrap();
                assert_eq!(
                    written.decode(target, &player).unwrap().items()[0].position_ms,
                    7810
                );
                assert!(matches!(
                    tracker.add_marker(&player, target, &row).unwrap().await,
                    Err(DbError::Conflict)
                ));
                let history_rows = client
                    .submit(|db| db.list(Collection::Progress, "").unwrap().len())
                    .unwrap()
                    .recv()
                    .await
                    .unwrap();
                assert_eq!(history_rows, 0, "explicit markers do not turn resume on");
                previous = Some(written);
            } else {
                assert_eq!(parsed.items()[0].position_ms, 7810);
                assert!(previous.as_ref().unwrap().decode(target, &player).is_none());
                let changed = path.clone();
                std::fs::write(&changed, b"different cut, same name").unwrap();
                client
                    .submit(move |db| {
                        let mut index = LibraryIndex::open(db).unwrap();
                        let file = AuthorizedFile {
                            path: changed.clone(),
                            captured: None,
                        };
                        let scan = index
                            .revision()
                            .scan(changed.parent().unwrap(), [Ok(file)])
                            .unwrap();
                        index.publish(db, scan).unwrap();
                    })
                    .unwrap()
                    .recv()
                    .await
                    .unwrap();
                assert!(matches!(
                    tracker.add_marker(&player, target, &row).unwrap().await,
                    Err(DbError::Stale)
                ));
            }
            player.close();
            assert!(tracker.add_marker(&player, target, &row).is_none());
            drop(history);
            worker.shutdown().unwrap();
        }
    });
}
