use super::*;
use iris_app::{Player, State};

const REQUEST: &str = "ef4c208a930b8fd1:250";
const ORIGIN: Duration = Duration::from_millis(400);
const TARGET: Duration = Duration::from_millis(5400);

fn right() -> (Player, Command) {
    let mut player = Player::default();
    let id = player.open("test.y4m".into()).unwrap().id();
    assert!(player.observe(
        id,
        State {
            paused: true,
            position: ORIGIN,
            duration: Some(Duration::from_secs(10)),
            ..State::default()
        }
    ));
    let command = player.command(Action::SeekBy(5)).unwrap();
    (player, command)
}

#[test]
fn reject_unbounded_delay_extra_fields_and_ambiguous_identity() {
    for bad in [
        "",
        "x:5",
        "ef4c208a930b8fd1:-1",
        "ef4c208a930b8fd1:+1",
        "ef4c208a930b8fd1:1001",
        "ef4c208a930b8fd1:1:0",
    ] {
        assert!(Meter::start(bad, ORIGIN).is_err());
    }
    assert!(Meter::start(REQUEST, Duration::from_secs(5)).is_err());
}

#[test]
fn hold_the_actual_command_once_then_wait_for_receipt_clock_and_correct_frame() {
    let (player, command) = right();
    let mut meter = Meter::start(REQUEST, ORIGIN).unwrap();
    assert!(meter.queue(command));
    let entered = meter.queued.unwrap().1;
    assert_eq!(
        meter.poll(ORIGIN, false, entered + Duration::from_millis(249)),
        Ok(Step::Wait)
    );
    let due = entered + Duration::from_millis(250);
    assert_eq!(meter.poll(ORIGIN, false, due), Ok(Step::Forward(command)));
    assert_eq!(meter.poll(ORIGIN, false, due), Ok(Step::Wait));
    meter.observe(
        Receipt::Applied(player.command(Action::SeekBy(5)).unwrap()),
        due,
    );
    assert_eq!(meter.poll(TARGET, true, due), Ok(Step::Wait));
    meter.observe(Receipt::Applied(command), due);
    assert_eq!(meter.poll(ORIGIN, true, due), Ok(Step::Wait));
    assert_eq!(meter.poll(TARGET, false, due), Ok(Step::Wait));
    assert_eq!(meter.poll(TARGET, true, due), Ok(Step::Verified));
}

#[test]
fn no_artificial_frame_for_control_and_no_acknowledging_rejected_seeks() {
    let (_, command) = right();
    let mut meter = Meter::start("ef4c208a930b8fd1:0", ORIGIN).unwrap();
    assert!(!meter.queue(command));
    assert_eq!(meter.forwarded, Some(meter.queued.unwrap().1));
    let now = meter.elapsed();
    meter.observe(Receipt::Rejected(command), now);
    assert!(meter.poll(TARGET, true, now).is_err());
}

#[test]
fn a_jump_before_forwarding_or_a_second_key_invalidates_measurement() {
    let (_, command) = right();
    let mut meter = Meter::start(REQUEST, ORIGIN).unwrap();
    assert!(meter.queue(command));
    assert!(meter.poll(TARGET, true, meter.elapsed()).is_err());
    let mut meter = Meter::start(REQUEST, ORIGIN).unwrap();
    assert!(meter.queue(command));
    assert!(meter.queue(command));
    assert!(meter.poll(ORIGIN, false, meter.elapsed()).is_err());
}

#[test]
fn early_or_duplicate_receipt_and_unrelated_action_are_invalid() {
    let (player, command) = right();
    let mut early = Meter::start(REQUEST, ORIGIN).unwrap();
    assert!(early.queue(command));
    early.observe(Receipt::Applied(command), early.elapsed());
    assert!(early.poll(ORIGIN, false, early.elapsed()).is_err());

    let mut other_key = Meter::start(REQUEST, ORIGIN).unwrap();
    assert!(other_key.queue(player.command(Action::Toggle).unwrap()));
    assert!(other_key.poll(ORIGIN, false, other_key.elapsed()).is_err());

    let mut duplicate = Meter::start("ef4c208a930b8fd1:0", ORIGIN).unwrap();
    assert!(!duplicate.queue(command));
    duplicate.observe(Receipt::Applied(command), duplicate.elapsed());
    duplicate.observe(Receipt::Applied(command), duplicate.elapsed());
    assert!(duplicate.poll(TARGET, true, duplicate.elapsed()).is_err());
}

#[test]
fn a_blue_frame_more_than_one_frame_from_target_is_insufficient() {
    let (_, command) = right();
    let mut meter = Meter::start("ef4c208a930b8fd1:0", ORIGIN).unwrap();
    assert!(!meter.queue(command));
    meter.observe(Receipt::Applied(command), meter.elapsed());
    let late = TARGET + Duration::from_millis(101);
    assert_eq!(meter.poll(late, true, meter.elapsed()), Ok(Step::Wait));
    assert!(meter.target.is_none());
    assert_eq!(
        meter.poll(TARGET, true, meter.elapsed()),
        Ok(Step::Verified)
    );
}
