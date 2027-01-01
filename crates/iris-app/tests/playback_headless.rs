use iris_app::{Action, Phase, Player, Receipt, State};
use std::path::PathBuf;
use std::time::Duration;

fn open_observed(name: &str, state: State) -> (Player, iris_app::LoadId) {
    let mut player = Player::default();
    let id = player.open(name.into()).unwrap().id();
    assert!(player.observe(id, state));
    (player, id)
}

fn at_speed(speed_percent: u16) -> State {
    State {
        speed_percent,
        ..State::default()
    }
}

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
    let (mut a, _) = open_observed(
        "a.mp4",
        State {
            volume: 37,
            ..State::default()
        },
    );
    let mut b = Player::default();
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
    let state = State {
        volume: 37,
        ..State::default()
    };
    let (mut player, first) = open_observed("one.mp4", state);
    let steps = [110, 120].map(|target| {
        let mut sent = None;
        assert!(player.submit(player.adjust_speed(10), |cmd| {
            sent = Some(cmd);
            cmd.action() == Action::SpeedPercent(target)
        }));
        sent.unwrap()
    });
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
    player.settle(Receipt::Rejected(steps[0]));
    assert_eq!(player.adjust_speed(10), Action::SpeedPercent(130));
    let second = player.open("two.mp4".into()).unwrap();
    assert_eq!(second.volume(), 37);
    assert!(player.observe(second.id(), state));
    assert_eq!(player.adjust_speed(10), Action::SpeedPercent(110));
    let mut current = None;
    assert!(player.submit(Action::SpeedPercent(120), |cmd| {
        current = Some(cmd);
        true
    }));
    player.settle(Receipt::Rejected(steps[1]));
    assert_eq!(player.adjust_speed(10), Action::SpeedPercent(130));
    player.settle(Receipt::Rejected(current.unwrap()));
    assert_eq!(player.adjust_speed(10), Action::SpeedPercent(110));
}

#[test]
fn frame_steps_and_relative_seeks_stay_bound_to_the_loaded_video() {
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

#[test]
fn a_hold_restores_the_last_accepted_speed_once_even_if_paused_or_busy() {
    let mut player = Player::default();
    let id = player.open("clip.mkv".into()).unwrap().id();
    assert!(!player.begin_speed_boost(300, |_| panic!("opening")));
    assert!(player.observe(id, State::default()));
    for rate in [200, 250, 300] {
        assert!(player.submit(Action::SpeedPercent(137), |_| true));
        assert!(!player.begin_speed_boost(rate, |_| false));
        assert!(player.end_speed_boost(|_| panic!("never boosted")));
        assert!(player.begin_speed_boost(rate, |cmd| cmd.action() == Action::SpeedPercent(rate)));
        assert!(!player.begin_speed_boost(200, |_| panic!("duplicate press")));
        assert!(player.observe(
            id,
            State {
                paused: true,
                ..at_speed(rate)
            }
        ));
        assert_eq!(player.adjust_speed(-1), Action::SpeedPercent(136));
        assert!(!player.end_speed_boost(|_| false));
        assert!(
            player
                .end_speed_boost(|cmd| cmd.id() == id && cmd.action() == Action::SpeedPercent(137))
        );
        assert_eq!(player.state().speed_percent, rate, "wait for observation");
        assert!(player.end_speed_boost(|_| panic!("duplicate release")));
        assert!(!player.begin_speed_boost(rate, |_| panic!("paused")));
        assert!(player.observe(id, at_speed(137)));
    }
}

#[test]
fn an_explicit_speed_or_a_new_load_supersedes_a_pending_restore() {
    let (mut player, id) = open_observed("clip.mkv", at_speed(137));
    assert!(player.begin_speed_boost(300, |_| true));
    assert!(player.observe(id, at_speed(300)));
    assert!(!player.submit(player.adjust_speed(5), |_| false));
    assert!(player.submit(player.adjust_speed(5), |cmd| cmd.action()
        == Action::SpeedPercent(142)));
    assert!(player.end_speed_boost(|_| panic!("superseded")));
    assert!(player.begin_speed_boost(250, |_| true));
    assert!(!player.end_speed_boost(|_| false));
    let next = player.open("clip.mkv".into()).unwrap().id();
    assert!(player.observe(next, State::default()));
    assert!(player.end_speed_boost(|_| panic!("different load")));
    assert_eq!(player.adjust_speed(1), Action::SpeedPercent(101));
}

#[test]
fn a_rejected_restore_retries_the_original_target_once_and_never_replays_an_old_hold() {
    let (mut player, id) = open_observed("clip.mkv", at_speed(137));
    assert!(player.begin_speed_boost(300, |_| true));
    assert!(player.observe(id, at_speed(300)));
    let mut restore = None;
    assert!(player.end_speed_boost(|cmd| {
        restore = Some(cmd);
        true
    }));
    let restore = restore.unwrap();
    assert_eq!(restore.action(), Action::SpeedPercent(137));
    assert!(player.settle(Receipt::Rejected(restore)));
    let mut retry = None;
    assert!(player.end_speed_boost(|cmd| {
        retry = Some(cmd);
        cmd.action() == restore.action()
    }));
    let retry = retry.unwrap();
    assert_ne!(restore, retry);
    assert!(!player.settle(Receipt::Rejected(restore)));
    assert_eq!(player.adjust_speed(1), Action::SpeedPercent(138));
    assert!(!player.settle(Receipt::Rejected(retry)));
    assert!(player.end_speed_boost(|_| panic!("unbounded retry")));
    assert!(player.begin_speed_boost(250, |_| true));
    assert!(player.end_speed_boost(|_| true));
    assert!(player.submit(Action::SpeedPercent(80), |_| true));
    assert!(!player.settle(Receipt::Rejected(restore)));
    assert!(player.end_speed_boost(|_| panic!("late restore")));
    assert_eq!(player.adjust_speed(1), Action::SpeedPercent(81));
}

#[test]
fn rejected_boost_start_and_window_close_never_retain_unapplied_speed_or_audio_targets() {
    let (mut player, id) = open_observed("clip.mkv", at_speed(100));
    let (mut q150, mut h250) = (None, None);
    assert!(player.submit(Action::SpeedPercent(150), |c| {
        q150 = Some(c);
        true
    }));
    assert!(player.begin_speed_boost(250, |c| {
        h250 = Some(c);
        true
    }));
    assert!(!player.settle(Receipt::Rejected(q150.unwrap())));
    assert!(!player.settle(Receipt::Rejected(h250.unwrap())));
    assert!(player.end_speed_boost(|_| panic!("rejected boost must not fire restore")));
    assert_eq!(player.adjust_speed(0), Action::SpeedPercent(100));
    assert!(player.begin_speed_boost(250, |_| true));
    for a in [
        Action::Volume(10),
        Action::Mute(true),
        Action::AudioDelayMs(350),
        Action::SpeedPercent(180),
    ] {
        assert!(player.submit(a, |_| true));
    }
    assert!(player.close() && !player.is_current(id));
    assert_eq!(
        (player.adjust_speed(0), player.adjust_volume(0)),
        (Action::SpeedPercent(100), Action::Volume(100))
    );
    assert_eq!(
        (player.toggle_mute(), player.adjust_audio_delay(0)),
        (Action::Mute(true), Action::AudioDelayMs(0))
    );
}
