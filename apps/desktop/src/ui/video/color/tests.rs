use super::*;
use crate::ui::kit::Change;
use iris_app::Player;

fn open() -> (Player, Colors, Target, State) {
    let mut player = Player::default();
    let owner = player.open("color-bars.mkv".into()).unwrap().id();
    let values = VideoAdjustments {
        revision: 7,
        ..Default::default()
    };
    let state = State {
        can_step_frames: true,
        video_adjustments: Some(values),
        ..Default::default()
    };
    assert!(player.observe(owner, state));
    let mut colors = Colors::new(owner);
    colors.observe(owner, state, &[]);
    (player, colors, Target { owner, values }, state)
}

fn queue(
    player: &Player,
    colors: &mut Colors,
    target: Target,
    choice: Choice,
    value: Option<i8>,
) -> Command {
    let action = colors.request(target, choice, value).unwrap();
    assert!(colors.permits(target, action));
    let command = player.command(action).unwrap();
    colors.submitted(command);
    assert!(colors.sent());
    assert!(!colors.permits(target, action));
    command
}

#[test]
fn software_audio_unconfirmed_and_expired_tracks_offer_no_actions() {
    let (_, mut colors, target, state) = open();
    for changed in [
        State {
            video_adjustments: None,
            ..state
        },
        State {
            can_step_frames: false,
            ..state
        },
        State {
            still_image: true,
            ..state
        },
        State {
            ended: true,
            ..state
        },
        State {
            video_adjustments: Some(VideoAdjustments::default()),
            ..state
        },
    ] {
        colors.observe(target.owner, changed, &[]);
        assert!(colors.target(Some(target.owner), changed).is_none());
        for choice in Choice::ALL {
            let control = colors.control(None, choice, Appearance::default());
            assert!(!control.enabled());
            assert!(control.reason().is_some());
        }
        assert!(
            colors
                .request(target, Choice::Slider(Axis::Gamma), Some(1))
                .is_none()
        );
    }
}

#[test]
fn only_confirmed_edits_advance_undo_and_reset_is_itself_reversible() {
    let (mut player, mut colors, mut target, mut state) = open();
    let neutral = target.values;
    let first = VideoAdjustments {
        brightness: -100,
        ..neutral
    };
    let second = VideoAdjustments {
        contrast: 40,
        ..first
    };
    let third = VideoAdjustments {
        saturation: -23,
        ..second
    };
    let fourth = VideoAdjustments {
        gamma: 100,
        ..third
    };
    for (choice, value, expected) in [
        (Choice::Slider(Axis::Brightness), Some(-100), first),
        (Choice::Slider(Axis::Contrast), Some(40), second),
        (Choice::Slider(Axis::Saturation), Some(-23), third),
        (Choice::Slider(Axis::Gamma), Some(100), fourth),
        (Choice::Undo, None, third),
        (Choice::Redo, None, fourth),
        (Choice::Reset, None, neutral),
        (Choice::Undo, None, fourth),
    ] {
        let command = queue(&player, &mut colors, target, choice, value);
        assert_eq!(command.action(), Action::VideoAdjust(expected));
        assert_eq!(colors.target(Some(target.owner), state), Some(target));
        assert!(colors.request(target, Choice::Reset, None).is_none());
        let duplicate = player.command(command.action()).unwrap();
        colors.observe(target.owner, state, &[Receipt::Applied(duplicate)]);
        assert!(colors.pending(target.owner));
        state.video_adjustments = Some(expected);
        assert!(player.observe(target.owner, state));
        colors.observe(target.owner, state, &[Receipt::Applied(command)]);
        assert!(!colors.pending(target.owner));
        target.values = expected;
        assert_eq!(colors.target(Some(target.owner), state), Some(target));
    }
}

#[test]
fn rejected_unsent_or_divergent_edits_never_create_history() {
    let (player, mut colors, target, mut state) = open();
    let choice = Choice::Slider(Axis::Gamma);
    assert!(colors.request(target, choice, Some(0)).is_none());
    assert!(colors.request(target, choice, Some(-101)).is_none());
    assert!(colors.request(target, choice, Some(9)).is_some());
    assert!(!colors.sent());
    let command = queue(&player, &mut colors, target, choice, Some(9));
    colors.observe(target.owner, state, &[Receipt::Rejected(command)]);
    assert!(colors.request(target, Choice::Undo, None).is_none());
    let command = queue(&player, &mut colors, target, choice, Some(12));
    state.video_adjustments.as_mut().unwrap().gamma = 6;
    colors.observe(target.owner, state, &[Receipt::Applied(command)]);
    let actual = colors.target(Some(target.owner), state).unwrap();
    assert_eq!(actual.values.gamma, 6);
    assert!(colors.request(actual, Choice::Undo, None).is_none());
    assert!(colors.request(target, choice, Some(5)).is_none());
}

#[test]
fn replacement_track_and_reopened_file_refuse_retained_events_and_late_receipts() {
    let (player, mut colors, old, mut state) = open();
    let choice = Choice::Slider(Axis::Brightness);
    let command = queue(&player, &mut colors, old, choice, Some(6));
    state.video_adjustments.as_mut().unwrap().revision = 8;
    colors.observe(old.owner, state, &[Receipt::Applied(command)]);
    let changed = colors.target(Some(old.owner), state).unwrap();
    assert!(!colors.pending(old.owner));
    assert!(colors.request(old, choice, Some(12)).is_none());
    assert!(colors.request(changed, Choice::Undo, None).is_none());
    let (next, mut fresh, current, next_state) = open();
    let another = queue(&next, &mut fresh, current, choice, Some(6));
    fresh.observe(old.owner, state, &[Receipt::Applied(command)]);
    fresh.observe(current.owner, next_state, &[Receipt::Rejected(command)]);
    assert!(fresh.pending(current.owner));
    assert!(fresh.target(Some(old.owner), next_state).is_none());
    fresh.observe(current.owner, next_state, &[Receipt::Rejected(another)]);
    assert!(!fresh.pending(current.owner));
    assert!(fresh.request(old, choice, Some(12)).is_none());
}

#[test]
fn numeric_inputs_and_labels_cover_the_same_four_signed_axes() {
    assert_eq!(Axis::numeric(f64::NAN), None);
    assert_eq!(Axis::numeric(f64::INFINITY), None);
    assert_eq!(Axis::numeric(101.), None);
    assert_eq!(Axis::numeric(-100.), Some(-100));
    assert_eq!(Axis::numeric(-4.6), Some(-5));
    assert_eq!(Axis::numeric(100.), Some(100));
    assert_eq!(Axis::position(0.), Some(-100));
    assert_eq!(Axis::position(0.5), Some(0));
    assert_eq!(Axis::position(1.), Some(100));
    assert_eq!(Axis::position(f32::NAN), None);
    assert_eq!(Axis::key("right", 99, true), Some(100));
    assert_eq!(Axis::key("left", -100, false), Some(-100));
    assert_eq!(Axis::key("left", 65, false), Some(64));
    assert_eq!(Axis::key("tab", 40, false), None);
    let mut en = Appearance::default();
    en.apply(Change::Language);
    let mut ids = std::collections::BTreeSet::new();
    for choice in Choice::ALL {
        assert!(ids.insert(choice.id()));
        assert_ne!(choice.name(en), choice.name(Appearance::default()));
    }
}

#[test]
fn history_is_bounded_and_a_new_edit_after_undo_replaces_only_the_redo_branch() {
    let (mut player, mut colors, mut target, mut state) = open();
    let apply = |player: &mut Player,
                 colors: &mut Colors,
                 target: &mut Target,
                 state: &mut State,
                 choice,
                 value| {
        let command = queue(player, colors, *target, choice, value);
        let Action::VideoAdjust(values) = command.action() else {
            panic!("expected a video adjustment")
        };
        state.video_adjustments = Some(values);
        assert!(player.observe(target.owner, *state));
        colors.observe(target.owner, *state, &[Receipt::Applied(command)]);
        target.values = values;
    };
    for value in 1..=40 {
        apply(
            &mut player,
            &mut colors,
            &mut target,
            &mut state,
            Choice::Slider(Axis::Gamma),
            Some(value),
        );
    }
    for expected in (8..40).rev() {
        apply(
            &mut player,
            &mut colors,
            &mut target,
            &mut state,
            Choice::Undo,
            None,
        );
        assert_eq!(target.values.gamma, expected);
    }
    assert!(colors.request(target, Choice::Undo, None).is_none());
    assert!(
        colors
            .control(Some(target), Choice::Redo, Appearance::default())
            .enabled()
    );
    apply(
        &mut player,
        &mut colors,
        &mut target,
        &mut state,
        Choice::Slider(Axis::Gamma),
        Some(-4),
    );
    assert!(colors.request(target, Choice::Redo, None).is_none());
    apply(
        &mut player,
        &mut colors,
        &mut target,
        &mut state,
        Choice::Undo,
        None,
    );
    assert_eq!(target.values.gamma, 8);
}

#[test]
fn busy_unavailable_and_external_changes_never_publish_optimistic_values() {
    let (player, mut colors, target, mut state) = open();
    let a = Appearance::default();
    assert!(!colors.control(Some(target), Choice::Reset, a).enabled());
    let command = queue(
        &player,
        &mut colors,
        target,
        Choice::Slider(Axis::Saturation),
        Some(40),
    );
    assert!(colors.status(Some(target), a).is_some());
    for choice in Choice::ALL {
        let control = colors.control(Some(target), choice, a);
        assert!(control.busy.is_some());
        assert!(!control.enabled());
    }
    state.video_adjustments.as_mut().unwrap().saturation = 40;
    colors.observe(target.owner, state, &[Receipt::Applied(command)]);
    let confirmed = colors.target(Some(target.owner), state).unwrap();
    assert!(colors.control(Some(confirmed), Choice::Undo, a).enabled());
    state.video_adjustments.as_mut().unwrap().brightness = -7;
    colors.observe(target.owner, state, &[]);
    let external = colors.target(Some(target.owner), state).unwrap();
    assert!(colors.request(external, Choice::Undo, None).is_none());
    assert!(colors.request(confirmed, Choice::Reset, None).is_none());
    assert!(!colors.control(Some(confirmed), Choice::Reset, a).enabled());
    assert!(colors.control(Some(external), Choice::Reset, a).enabled());
    state.video_adjustments = None;
    colors.observe(target.owner, state, &[]);
    assert!(!colors.control(None, Choice::Reset, a).enabled());
    assert!(colors.request(external, Choice::Reset, None).is_none());
}

#[test]
fn the_player_must_accept_the_live_request_before_its_receipt_can_change_history() {
    let (mut player, mut colors, target, mut state) = open();
    let choice = Choice::Slider(Axis::Contrast);
    let action = colors.request(target, choice, Some(27)).unwrap();
    assert!(!player.submit(action, |_| false));
    assert!(!colors.sent());
    let action = colors.request(target, choice, Some(27)).unwrap();
    let (peer, _, _, _) = open();
    colors.submitted(peer.command(action).unwrap());
    assert!(colors.permits(target, action));
    assert!(!colors.permits(target, Action::Toggle));
    let mut queued = None;
    assert!(player.submit(action, |command| {
        queued = Some(command);
        true
    }));
    let command = queued.unwrap();
    colors.submitted(command);
    assert!(colors.sent());
    assert_eq!(player.state().video_adjustments, Some(target.values));
    state.video_adjustments.as_mut().unwrap().contrast = 27;
    assert!(player.observe(target.owner, state));
    colors.observe(target.owner, player.state(), &[Receipt::Applied(command)]);
    let current = colors.target(Some(target.owner), player.state()).unwrap();
    assert_eq!(current.values.contrast, 27);
    assert_eq!(
        colors.request(current, Choice::Undo, None),
        Some(Action::VideoAdjust(target.values))
    );
}
