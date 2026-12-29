use super::*;
use crate::profile::ProfileWorker;
use futures::executor::block_on;
use iris_app::{Action, Player, State};
use std::time::Duration;
use tempfile::TempDir;

fn sample(directory: &std::path::Path, rule: FolderSkip) -> (Player, LoadId, Untracked) {
    let mut player = Player::default();
    let request = player.open(directory.join("episode.mkv")).unwrap();
    let clock = FolderClock::open(&player, ProfileMode::Normal, &request, rule).unwrap();
    (
        player,
        request.id(),
        Untracked {
            clock,
            pending: vec![],
            automatic: None,
        },
    )
}

fn state(position: u64) -> State {
    State {
        position: Duration::from_secs(position),
        duration: Some(Duration::from_secs(100)),
        can_step_frames: true,
        ..State::default()
    }
}

#[test]
fn manual_seek_before_first_advance_never_triggers_the_intro_and_stale_receipts_do_not_unlock_it() {
    let root = TempDir::new().unwrap();
    let rule = FolderSkip {
        intro_seconds: 30,
        outro_seconds: 10,
    };
    let (mut player, id, mut tracking) = sample(root.path(), rule);
    player.observe(id, state(0));
    let manual = player
        .command(Action::Seek(Duration::from_secs(3)))
        .unwrap();
    let unrelated = player
        .command(Action::Seek(Duration::from_secs(5)))
        .unwrap();
    tracking.submitted(manual);
    assert!(tracking.waiting(&[Receipt::Applied(unrelated)]));
    assert!(tracking.waiting(&[]));
    player.observe(id, state(3));
    assert!(tracking.waiting(&[Receipt::Applied(manual)]));
    assert!(!tracking.waiting(&[]));
    assert_eq!(
        tracking
            .clock
            .observe(&player, Activity::Playback, Instant::now()),
        None
    );
}

#[test]
fn a_late_read_does_not_reactivate_cleared_cuts_in_a_second_window() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let request = Player::default().open(root.path().join("one.mkv")).unwrap();
        let folder = Folder::capture(&client, ProfileMode::Normal, &request).unwrap();
        let initial = folder.read(&client).await.unwrap();
        let rule = FolderSkip {
            intro_seconds: 10,
            outro_seconds: 20,
        };
        let saved = initial
            .write(&client, rule)
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
        let mut directories = Directories::default();
        let first = directories.attach(saved);
        let cleared = saved
            .write(&client, FolderSkip::default())
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
        let second = directories.attach(cleared);
        let late = directories.attach(saved);
        assert!(Rc::ptr_eq(&first, &second) && Rc::ptr_eq(&first, &late));
        assert_eq!(first.get().snapshot.rule, FolderSkip::default());
        assert_eq!(first.get().snapshot.revision, cleared.revision);
        worker.shutdown().unwrap();
    });
}
