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

#[test]
fn two_windows_reject_each_others_frames_and_closed_results() {
    use iris_app::{Action, State};
    let mut a = Player::default();
    let mut b = Player::default();
    let first = a.open("same.mp4".into()).unwrap();
    let second = b.open("same.mp4".into()).unwrap();
    let paused = State {
        paused: true,
        ..State::default()
    };
    assert_ne!(first.id(), second.id());
    assert!(!a.observe(second.id(), paused));
    assert!(a.observe(first.id(), paused));
    assert_eq!(a.phase(), Phase::Paused);
    assert_eq!(b.phase(), Phase::Opening);
    assert_eq!(a.command(Action::Toggle).unwrap().id(), first.id());
    assert_eq!(a.phase(), Phase::Paused);
    assert!(a.close());
    assert!(a.command(Action::Toggle).is_none());
    assert!(!a.observe(first.id(), paused));
    assert!(b.observe(second.id(), State::default()));
    assert_eq!(b.phase(), Phase::Playing);
}

#[test]
fn a_new_file_keeps_window_volume_even_before_a_pending_change_is_observed() {
    use iris_app::{Action, State};
    let mut a = Player::default();
    let mut b = Player::default();
    let first = a.open("a.mp4".into()).unwrap();
    assert!(a.observe(
        first.id(),
        State {
            volume: 37,
            ..State::default()
        }
    ));
    let next = a.open("b.mp4".into()).unwrap();
    assert_eq!(next.volume(), 37);
    assert!(a.observe(
        next.id(),
        State {
            volume: 37,
            ..State::default()
        }
    ));
    assert!(a.submit(Action::Volume(0), |_| true));
    assert_eq!(a.state().volume, 37);
    assert_eq!(a.open("c.mp4".into()).unwrap().volume(), 0);
    assert_eq!(b.open("a.mp4".into()).unwrap().volume(), 100);
    assert!(!a.submit(Action::Volume(75), |_| true));
}

#[test]
fn rapid_steps_follow_the_last_queued_target_without_predicting_the_clock() {
    use iris_app::{Action, State};
    let mut player = Player::default();
    let first = player.open("one.mp4".into()).unwrap().id();
    let state = State {
        volume: 37,
        ..State::default()
    };
    assert!(player.observe(first, state));
    for target in [110, 120] {
        assert!(player.submit(player.adjust_speed(10), |cmd| cmd.action()
            == Action::SpeedPercent(target)));
    }
    assert!(player.submit(player.adjust_volume(-5), |cmd| cmd.action()
        == Action::Volume(32)));
    assert!(player.submit(player.adjust_volume(5), |cmd| cmd.action()
        == Action::Volume(37)));
    assert!(!player.submit(player.adjust_volume(5), |_| false));
    assert!(!player.submit(player.adjust_speed(-10), |_| false));
    assert_eq!(player.state(), state);
    // The first command has taken effect but the next one is still queued.
    assert!(player.observe(first, state));
    assert!(player.observe(
        first,
        State {
            volume: 32,
            speed_percent: 110,
            ..state
        }
    ));
    assert_eq!(player.adjust_speed(-10), Action::SpeedPercent(110));
    assert_eq!(player.adjust_volume(5), Action::Volume(42));
    player.rejected(first, Action::SpeedPercent(110));
    assert_eq!(player.adjust_speed(10), Action::SpeedPercent(130));
    let second = player.open("two.mp4".into()).unwrap();
    assert_eq!(second.volume(), 37);
    assert!(player.observe(second.id(), state));
    assert_eq!(player.adjust_speed(10), Action::SpeedPercent(110));
    assert!(player.submit(Action::SpeedPercent(120), |_| true));
    player.rejected(first, Action::SpeedPercent(120));
    assert_eq!(player.adjust_speed(10), Action::SpeedPercent(130));
    player.rejected(second.id(), Action::SpeedPercent(120));
    assert_eq!(player.adjust_speed(10), Action::SpeedPercent(110));
}

#[test]
fn frame_steps_and_relative_seeks_stay_bound_to_the_loaded_video() {
    use iris_app::{Action, State};
    use std::time::Duration;

    let mut player = Player::default();
    let id = player.open("clip.mkv".into()).unwrap().id();
    assert!(!player.submit(Action::FrameForward, |_| panic!("opening")));
    assert!(player.observe(id, State::default()));
    for action in [Action::FrameForward, Action::FrameBack, Action::SeekBy(5)] {
        assert!(!player.submit(action, |_| panic!("missing video or duration")));
    }
    let state = State {
        can_step_frames: true,
        paused: true,
        duration: Some(Duration::from_millis(7500)),
        position: Duration::from_millis(3100),
        ..State::default()
    };
    assert!(player.observe(id, state));
    for action in [
        Action::FrameForward,
        Action::FrameBack,
        Action::SeekBy(1),
        Action::SeekBy(1),
    ] {
        assert!(player.submit(action, |c| c.id() == id && c.action() == action));
    }
    for (request, bounded) in [
        (i32::MIN, Duration::ZERO),
        (i32::MAX, Duration::from_millis(7500)),
    ] {
        assert!(player.submit(Action::SeekBy(request), |c| c.action()
            == Action::Seek(bounded)));
    }
    assert!(player.command(Action::SeekBy(0)).is_none());
    assert_eq!(player.state(), state);
    assert!(player.observe(
        id,
        State {
            ended: true,
            ..state
        }
    ));
    assert!(player.command(Action::FrameForward).is_none());
    assert_eq!(player.command(Action::FrameBack).unwrap().id(), id);

    let next = player.open("audio.wav".into()).unwrap().id();
    assert!(!player.observe(id, state));
    assert!(player.observe(
        next,
        State {
            can_step_frames: false,
            ..state
        }
    ));
    assert!(player.command(Action::FrameBack).is_none());
    assert!(player.command(Action::FrameForward).is_none());
    assert_eq!(player.command(Action::SeekBy(-5)).unwrap().id(), next);
}
