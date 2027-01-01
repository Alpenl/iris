use super::*;
use iris_app::{
    LocalBatch, LocalInput, Phase, Player, QueueAction, QueueStep, State,
    transport_target::TransportTargets,
};

#[test]
fn preview_and_its_next_row_are_never_a_fallback_or_the_main_queue() {
    let batch = LocalBatch::route(["one.mp4", "two.mp4"].map(|name| LocalInput::File(name.into())));
    let mut main = Player::default();
    let mut preview = Player::default();
    let mut targets = TransportTargets::default();
    let a_open = main.open_batch(&batch, 0).unwrap();
    let a = a_open.id();
    assert!(main.observe(a, State::default()));
    targets.selected(&a_open);
    targets.observe(a, main.phase(), &[]);
    let selected = targets.selection();
    let mode = ReferenceMode::Preview;
    let mut old = None;
    for row in [1, 0, 1] {
        let request = preview.open_batch(&batch, row).unwrap();
        let id = request.id();
        let mut levels = request.levels();
        levels.muted |= mode.preview();
        assert!(levels.muted);
        if mode.preview() {
            targets.advance(old, id);
        } else {
            targets.selected(&request);
        }
        assert!(preview.observe(
            id,
            State {
                muted: levels.muted,
                ..State::default()
            }
        ));
        targets.observe(id, preview.phase(), &[]);
        assert_eq!(preview.queue_row(), Some(row));
        assert!(main.is_current(a));
        assert_eq!(main.queue_row(), Some(0));
        assert_eq!(targets.selection(), selected);
        old = Some(id);
    }
    targets.retire(a);
    assert_eq!(targets.target(), None);
    let Some(QueueAction::Open(next)) = main.step_queue(QueueStep::Next) else {
        panic!("reference displaced the main queue");
    };
    assert_eq!(next.path(), std::path::Path::new("two.mp4"));
}

#[test]
fn only_confirmed_sound_on_this_load_promotes_the_preview() {
    let mut mode = ReferenceMode::Preview;
    let mut player = Player::default();
    let muted = State {
        muted: true,
        ..State::default()
    };
    let first = player.open("a.mp4".into()).unwrap().id();
    assert!(player.observe(first, muted));
    let stale = player.command(Action::Mute(false)).unwrap();
    let current = player.open("a.mp4".into()).unwrap().id();
    assert!(player.observe(current, muted));
    let unmute = player.command(Action::Mute(false)).unwrap();
    assert!(mode.claims(unmute.action()));
    for action in [
        Action::Toggle,
        Action::SeekBy(5),
        Action::Replay,
        Action::Volume(0),
        Action::Mute(true),
    ] {
        assert!(!mode.claims(action));
    }
    assert!(!mode.confirm(
        current,
        &[Receipt::Applied(stale), Receipt::Rejected(unmute)]
    ));
    assert!(mode.preview());
    let volume = player.command(Action::Volume(40)).unwrap();
    assert!(mode.claims(volume.action()));
    assert!(mode.confirm(current, &[Receipt::Applied(volume)]));
    assert!(!mode.confirm(current, &[Receipt::Applied(volume)]));
    assert_eq!(mode, ReferenceMode::Play);
    assert!(mode.claims(Action::Toggle));
}

#[test]
fn explicit_reference_control_can_pause_but_a_late_reply_cannot_retarget() {
    let mut main = Player::default();
    let mut reference = Player::default();
    let mut targets = TransportTargets::default();
    let a_open = main.open("main.wav".into()).unwrap();
    let a = a_open.id();
    let b = reference.open("reference.wav".into()).unwrap().id();
    assert!(main.observe(a, State::default()));
    assert!(reference.observe(
        b,
        State {
            muted: true,
            ..State::default()
        }
    ));
    targets.selected(&a_open);
    targets.observe(a, Phase::Playing, &[]);
    targets.advance(None, b);
    targets.observe(b, Phase::Playing, &[]);
    let mut mode = ReferenceMode::Preview;
    let sound = reference.command(Action::Mute(false)).unwrap();
    assert!(mode.claims(sound.action()));
    targets.submitted(sound);
    assert_eq!(targets.target(), Some(a));
    let later = main.command(Action::Volume(35)).unwrap();
    targets.submitted(later);
    targets.observe(a, Phase::Playing, &[Receipt::Applied(later)]);
    let ack = [Receipt::Applied(sound)];
    assert!(mode.confirm(b, &ack));
    targets.observe(b, Phase::Playing, &ack);
    assert_eq!(targets.target(), Some(a));
    let pause = reference.command(Action::Toggle).unwrap();
    assert!(mode.claims(pause.action()));
    targets.submitted(pause);
    targets.observe(b, Phase::Paused, &[Receipt::Applied(pause)]);
    assert_eq!(targets.target(), Some(b));
    targets.retire(b);
    targets.observe(b, Phase::Playing, &ack);
    assert_eq!(targets.target(), Some(a));
}
