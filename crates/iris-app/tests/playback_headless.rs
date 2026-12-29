use iris_app::{Phase, Player};
use std::path::PathBuf;

#[test]
fn a_reopened_path_gets_a_distinct_load_and_rejects_late_completion() {
    let mut player = Player::default();
    let file = PathBuf::from("a.mp4");
    let first = player.open(file.clone()).unwrap();
    let second = player.open("b.mp4".into()).unwrap();
    let last = player.open(file).unwrap();
    assert_ne!(first.id(), last.id());
    assert!(!player.failed(first.id()));
    assert!(!player.failed(second.id()));
    assert_eq!(player.phase(), Phase::Opening);
    assert!(player.failed(last.id()));
    assert_eq!(player.phase(), Phase::Failed);
    assert!(!player.failed(last.id()));
    player.close();
    assert!(player.open("c.mp4".into()).is_none());
}

#[test]
fn closing_revokes_in_flight_work_before_backend_release() {
    let mut player = Player::default();
    let request = player.open("test.mov".into()).unwrap();
    assert!(player.close());
    assert!(!player.close());
    assert!(!player.failed(request.id()));
    assert_eq!(player.phase(), Phase::Closed);
}
